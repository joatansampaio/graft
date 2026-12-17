use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow};
use futures::TryStreamExt as _;
use tiberius::{
    AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSql as _, QueryItem, SqlBrowser,
};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt as _};

use crate::connection_store::{Authentication, ConnectionProfile};

pub type SqlClient = Client<Compat<TcpStream>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Rows past this limit are read from the server and dropped, so a careless `SELECT *` on a
/// large table cannot exhaust memory.
pub const MAX_ROWS_PER_RESULT_SET: usize = 100_000;

#[derive(Clone)]
pub enum Credential {
    SqlLogin { user: String, password: String },
    AccessToken(String),
    ConnectionString(String),
}

#[derive(Clone)]
pub struct ConnectionParameters {
    pub server: String,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub credential: Credential,
    pub encrypt: bool,
    pub trust_server_certificate: bool,
}

impl ConnectionParameters {
    /// `secret` is the password for a SQL login and the access token for Entra ID.
    pub fn new(profile: &ConnectionProfile, secret: String) -> Self {
        let credential = match profile.authentication {
            Authentication::SqlLogin => Credential::SqlLogin {
                user: profile.user.clone(),
                password: secret,
            },
            Authentication::EntraId { .. } => Credential::AccessToken(secret),
            Authentication::ConnectionString => Credential::ConnectionString(secret),
        };
        Self {
            server: profile.server.clone(),
            port: profile.port,
            database: profile.database.clone(),
            credential,
            encrypt: profile.encrypt,
            trust_server_certificate: profile.trust_server_certificate,
        }
    }

    fn to_config(&self) -> Result<Config> {
        // A connection string carries its own server, database, login and encryption settings.
        if let Credential::ConnectionString(connection_string) = &self.credential {
            let mut config = Config::from_ado_string(connection_string)
                .map_err(|error| anyhow!("the connection string isn't valid: {error}"))?;
            config.application_name("Graft");
            return Ok(config);
        }
        let address = parse_server(&self.server)?;
        let mut config = Config::new();
        config.host(&address.host);
        if let Some(instance) = &address.instance {
            config.instance_name(instance);
        }
        if let Some(port) = self.port.or(address.port) {
            config.port(port);
        }
        if let Some(database) = self
            .database
            .as_ref()
            .map(|database| database.trim())
            .filter(|database| !database.is_empty())
        {
            config.database(database);
        }
        config.application_name("Graft");
        config.authentication(match &self.credential {
            Credential::SqlLogin { user, password } => AuthMethod::sql_server(user, password),
            Credential::AccessToken(token) => AuthMethod::aad_token(token),
            Credential::ConnectionString(_) => {
                return Err(anyhow!("a connection string has its own login"));
            }
        });
        config.encryption(if self.encrypt {
            EncryptionLevel::Required
        } else {
            EncryptionLevel::Off
        });
        if self.trust_server_certificate {
            config.trust_cert();
        }
        Ok(config)
    }
}

/// Checks a connection string before it's saved, so a typo shows in the dialog.
pub fn validate_connection_string(connection_string: &str) -> Result<()> {
    Config::from_ado_string(connection_string)
        .map(|_| ())
        .map_err(|error| anyhow!("The connection string isn't valid: {error}"))
}

#[derive(Debug, PartialEq)]
struct ServerAddress {
    host: String,
    instance: Option<String>,
    port: Option<u16>,
}

fn parse_server(server: &str) -> Result<ServerAddress> {
    let server = server.trim();
    let server = server
        .strip_prefix("tcp:")
        .or_else(|| server.strip_prefix("TCP:"))
        .unwrap_or(server);
    let (rest, port) = match server.rsplit_once(',') {
        Some((rest, port)) => {
            let port = port
                .trim()
                .parse::<u16>()
                .with_context(|| format!("invalid port in server name: {port:?}"))?;
            (rest.trim(), Some(port))
        }
        None => (server, None),
    };
    let (host, instance) = match rest.split_once('\\') {
        Some((host, instance)) => (host.trim(), Some(instance.trim().to_string())),
        None => (rest, None),
    };
    if host.is_empty() {
        return Err(anyhow!("the server name is empty"));
    }
    let host = if host == "." || host.eq_ignore_ascii_case("(local)") {
        "localhost"
    } else {
        host
    };
    Ok(ServerAddress {
        host: host.to_string(),
        instance: instance.filter(|instance| !instance.is_empty()),
        port,
    })
}

pub async fn connect(parameters: ConnectionParameters) -> Result<SqlClient> {
    let mut config = parameters.to_config()?;
    tokio::time::timeout(CONNECT_TIMEOUT, async move {
        let tcp = TcpStream::connect_named(&config).await?;
        tcp.set_nodelay(true)?;
        match Client::connect(config.clone(), tcp.compat_write()).await {
            Ok(client) => Ok(client),
            // Azure SQL redirects the login to another gateway.
            Err(tiberius::error::Error::Routing { host, port }) => {
                config.host(&host);
                config.port(port);
                let tcp = TcpStream::connect(config.get_addr()).await?;
                tcp.set_nodelay(true)?;
                Ok(Client::connect(config, tcp.compat_write()).await?)
            }
            Err(error) => Err(error.into()),
        }
    })
    .await
    .map_err(|_| anyhow!("the connection timed out after {CONNECT_TIMEOUT:?}"))?
}

pub async fn server_version(client: &mut SqlClient) -> Result<String> {
    let row = client
        .simple_query("SELECT @@VERSION")
        .await?
        .into_row()
        .await?
        .context("the server returned no version")?;
    let version: Option<&str> = row.get(0);
    Ok(version
        .and_then(|version| version.lines().next())
        .unwrap_or_default()
        .to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub text: String,
    /// Zero-based line of the batch in the editor, so server line numbers can be translated.
    pub start_line: usize,
}

/// Splits a script on `GO` separator lines, the way `sqlcmd` and SSMS do. `GO` is not T-SQL:
/// the server rejects it, so the client must remove it. `GO n` runs the batch `n` times.
pub fn split_batches(script: &str, first_line: usize) -> Vec<Batch> {
    let mut batches = Vec::new();
    let mut current = String::new();
    let mut current_start = first_line;
    for (index, line) in script.lines().enumerate() {
        let line_number = first_line + index;
        if let Some(repeat) = parse_go_line(line) {
            if !current.trim().is_empty() {
                for _ in 0..repeat {
                    batches.push(Batch {
                        text: current.clone(),
                        start_line: current_start,
                    });
                }
            }
            current.clear();
            current_start = line_number + 1;
            continue;
        }
        if current.is_empty() && line.trim().is_empty() {
            current_start = line_number + 1;
            continue;
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        batches.push(Batch {
            text: current,
            start_line: current_start,
        });
    }
    batches
}

fn parse_go_line(line: &str) -> Option<usize> {
    let mut words = line.split_whitespace();
    let first = words.next()?;
    if !first.eq_ignore_ascii_case("go") {
        return None;
    }
    match (words.next(), words.next()) {
        (None, _) => Some(1),
        (Some(count), None) => count.parse::<usize>().ok().filter(|count| *count > 0),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub total_rows: usize,
}

impl ResultSet {
    pub fn is_truncated(&self) -> bool {
        self.total_rows > self.rows.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Info,
    Error,
}

#[derive(Clone, Debug)]
pub struct QueryMessage {
    pub kind: MessageKind,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct QueryOutcome {
    pub result_sets: Vec<ResultSet>,
    pub messages: Vec<QueryMessage>,
    pub elapsed: Duration,
}

impl QueryOutcome {
    pub fn has_errors(&self) -> bool {
        self.messages
            .iter()
            .any(|message| message.kind == MessageKind::Error)
    }
}

/// Runs the batches in order and stops at the first one that fails, like SSMS. Returns whether
/// the connection can still be used: after a network or protocol error it cannot.
pub async fn run_batches(client: &mut SqlClient, batches: &[Batch]) -> (QueryOutcome, bool) {
    let started = Instant::now();
    let mut outcome = QueryOutcome::default();
    let mut connection_usable = true;
    let batch_count = batches.len();
    for (index, batch) in batches.iter().enumerate() {
        let first_result_set = outcome.result_sets.len();
        let result = run_batch(client, batch, &mut outcome.result_sets).await;
        for result_set in &outcome.result_sets[first_result_set..] {
            let mut text = format!("({} rows)", result_set.total_rows);
            if result_set.is_truncated() {
                text.push_str(&format!(
                    ", only the first {} rows are shown",
                    result_set.rows.len()
                ));
            }
            outcome.messages.push(QueryMessage {
                kind: MessageKind::Info,
                text,
            });
        }
        if let Err(error) = result {
            let prefix = if batch_count > 1 {
                format!("Batch {}: ", index + 1)
            } else {
                String::new()
            };
            outcome.messages.push(QueryMessage {
                kind: MessageKind::Error,
                text: format!("{prefix}{}", describe_error(&error, batch)),
            });
            connection_usable = matches!(error, tiberius::error::Error::Server(_));
            break;
        }
    }
    if !outcome.has_errors() {
        outcome.messages.push(QueryMessage {
            kind: MessageKind::Info,
            text: "Commands completed successfully.".to_string(),
        });
    }
    outcome.elapsed = started.elapsed();
    (outcome, connection_usable)
}

async fn run_batch(
    client: &mut SqlClient,
    batch: &Batch,
    result_sets: &mut Vec<ResultSet>,
) -> tiberius::Result<()> {
    let mut stream = client.simple_query(batch.text.as_str()).await?;
    let mut current: Option<ResultSet> = None;
    while let Some(item) = stream.try_next().await? {
        match item {
            QueryItem::Metadata(metadata) => {
                result_sets.extend(current.take());
                current = Some(ResultSet {
                    columns: metadata
                        .columns()
                        .iter()
                        .enumerate()
                        .map(|(index, column)| {
                            if column.name().is_empty() {
                                format!("(No column name {})", index + 1)
                            } else {
                                column.name().to_string()
                            }
                        })
                        .collect(),
                    rows: Vec::new(),
                    total_rows: 0,
                });
            }
            QueryItem::Row(row) => {
                let result_set = current.get_or_insert_with(ResultSet::default);
                result_set.total_rows += 1;
                if result_set.rows.len() < MAX_ROWS_PER_RESULT_SET {
                    result_set.rows.push(
                        row.cells()
                            .map(|(_, data)| format_cell(data).unwrap_or_else(|| "NULL".into()))
                            .collect(),
                    );
                }
            }
        }
    }
    result_sets.extend(current.take());
    Ok(())
}

fn describe_error(error: &tiberius::error::Error, batch: &Batch) -> String {
    match error {
        tiberius::error::Error::Server(token) => {
            // The server counts lines from the start of the batch, starting at 1.
            let line = batch.start_line + (token.line() as usize).max(1);
            format!(
                "Msg {}, Level {}, State {}, Line {}: {}",
                token.code(),
                token.class(),
                token.state(),
                line,
                token.message()
            )
        }
        other => other.to_string(),
    }
}

fn format_cell(data: &ColumnData<'static>) -> Option<String> {
    use tiberius::time::chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
    match data {
        ColumnData::U8(value) => value.map(|value| value.to_string()),
        ColumnData::I16(value) => value.map(|value| value.to_string()),
        ColumnData::I32(value) => value.map(|value| value.to_string()),
        ColumnData::I64(value) => value.map(|value| value.to_string()),
        ColumnData::F32(value) => value.map(|value| value.to_string()),
        ColumnData::F64(value) => value.map(|value| value.to_string()),
        ColumnData::Bit(value) => value.map(|value| if value { "1" } else { "0" }.to_string()),
        ColumnData::String(value) => value.as_ref().map(|value| value.to_string()),
        ColumnData::Guid(value) => value.map(|value| value.to_string().to_uppercase()),
        ColumnData::Binary(value) => value.as_ref().map(|bytes| {
            let mut text = String::with_capacity(2 + bytes.len() * 2);
            text.push_str("0x");
            for byte in bytes.iter() {
                write!(text, "{byte:02X}").ok();
            }
            text
        }),
        ColumnData::Numeric(value) => value.map(|value| value.to_string()),
        ColumnData::Xml(value) => value.as_ref().map(|value| value.to_string()),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            formatted(NaiveDateTime::from_sql(data), |value| {
                value.format("%Y-%m-%d %H:%M:%S%.f").to_string()
            })
        }
        ColumnData::Date(_) => formatted(NaiveDate::from_sql(data), |value| {
            value.format("%Y-%m-%d").to_string()
        }),
        ColumnData::Time(_) => formatted(NaiveTime::from_sql(data), |value| {
            value.format("%H:%M:%S%.f").to_string()
        }),
        ColumnData::DateTimeOffset(_) => {
            formatted(DateTime::<FixedOffset>::from_sql(data), |value| {
                value.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string()
            })
        }
    }
}

fn formatted<T>(
    value: tiberius::Result<Option<T>>,
    format: impl FnOnce(T) -> String,
) -> Option<String> {
    match value {
        Ok(value) => value.map(format),
        Err(error) => Some(format!("<{error}>")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_connection_strings_set_the_whole_connection() {
        let connection_string = "Server=tcp:db.local,1444;Database=Tmly;User Id=sa;Password=x;TrustServerCertificate=True";
        assert!(validate_connection_string(connection_string).is_ok());
        let parameters = ConnectionParameters {
            server: "ignored".into(),
            port: Some(1),
            database: None,
            credential: Credential::ConnectionString(connection_string.into()),
            encrypt: true,
            trust_server_certificate: false,
        };
        let config = parameters.to_config().expect("a valid connection string");
        assert_eq!(
            config.get_addr(),
            "db.local:1444",
            "the string's server wins"
        );
    }

    #[test]
    fn test_parse_server() {
        assert_eq!(
            parse_server("db.example.com").ok(),
            Some(ServerAddress {
                host: "db.example.com".into(),
                instance: None,
                port: None
            })
        );
        assert_eq!(
            parse_server("tcp:db.example.com,1500").ok(),
            Some(ServerAddress {
                host: "db.example.com".into(),
                instance: None,
                port: Some(1500)
            })
        );
        assert_eq!(
            parse_server(r".\SQLEXPRESS").ok(),
            Some(ServerAddress {
                host: "localhost".into(),
                instance: Some("SQLEXPRESS".into()),
                port: None
            })
        );
        assert!(parse_server("host,notaport").is_err());
        assert!(parse_server("  ").is_err());
    }

    #[test]
    fn test_split_batches() {
        let script = "SELECT 1\nGO\n\nSELECT 2\nSELECT 3\ngo 2\nPRINT 'x'";
        let batches = split_batches(script, 10);
        assert_eq!(
            batches,
            vec![
                Batch {
                    text: "SELECT 1\n".into(),
                    start_line: 10
                },
                Batch {
                    text: "SELECT 2\nSELECT 3\n".into(),
                    start_line: 13
                },
                Batch {
                    text: "SELECT 2\nSELECT 3\n".into(),
                    start_line: 13
                },
                Batch {
                    text: "PRINT 'x'\n".into(),
                    start_line: 16
                },
            ]
        );
    }

    #[test]
    fn test_go_is_only_a_separator_on_its_own_line() {
        let batches = split_batches("SELECT 'GO'\nGOTO label\nGO\n", 0);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].text, "SELECT 'GO'\nGOTO label\n");
    }

    /// Needs a real server: `MSSQL_TEST_SERVER`, `MSSQL_TEST_USER` and `MSSQL_TEST_PASSWORD`.
    #[test]
    #[ignore]
    fn test_against_live_server() -> Result<()> {
        let parameters = ConnectionParameters {
            server: std::env::var("MSSQL_TEST_SERVER").unwrap_or_else(|_| "localhost".into()),
            port: None,
            database: None,
            credential: Credential::SqlLogin {
                user: std::env::var("MSSQL_TEST_USER").unwrap_or_else(|_| "sa".into()),
                password: std::env::var("MSSQL_TEST_PASSWORD")
                    .context("set MSSQL_TEST_PASSWORD")?,
            },
            encrypt: true,
            trust_server_certificate: true,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let mut client = connect(parameters).await?;
            assert!(server_version(&mut client).await?.contains("SQL Server"));

            let script = "CREATE TABLE #items (id int, name nvarchar(20), created datetime2, price decimal(9,2), flag bit, data varbinary(4))\n\
                INSERT INTO #items VALUES (1, N'one', '2026-01-02T03:04:05', 1.50, 1, 0x0A0B), (2, NULL, NULL, NULL, 0, NULL)\n\
                GO\n\
                SELECT * FROM #items ORDER BY id; SELECT COUNT(*) FROM #items\n\
                GO\n\
                SELECT * FROM missing_table\n\
                GO\n\
                SELECT 'never runs'\n";
            let (outcome, usable) = run_batches(&mut client, &split_batches(script, 0)).await;
            assert!(usable, "a server error keeps the connection");
            assert_eq!(outcome.result_sets.len(), 2);
            let items = &outcome.result_sets[0];
            assert_eq!(items.columns, ["id", "name", "created", "price", "flag", "data"]);
            assert_eq!(
                items.rows,
                [
                    ["1", "one", "2026-01-02 03:04:05", "1.50", "1", "0x0A0B"],
                    ["2", "NULL", "NULL", "NULL", "0", "NULL"],
                ]
            );
            assert_eq!(outcome.result_sets[1].columns, ["(No column name 1)"]);
            let error = outcome
                .messages
                .iter()
                .find(|message| message.kind == MessageKind::Error)
                .context("the missing table reports an error")?;
            assert!(error.text.contains("Batch 3"), "{}", error.text);
            assert!(error.text.contains("Line 6"), "{}", error.text);

            let (outcome, _) =
                run_batches(&mut client, &split_batches("SELECT COUNT(*) FROM #items", 0)).await;
            assert_eq!(outcome.result_sets[0].rows, [["2"]], "the session is kept");
            anyhow::Ok(())
        })
    }
}
