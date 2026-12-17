use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, anyhow};
use collections::HashSet;
use fs::Fs;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Context, Entity, Global, SharedString, Task};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FolderId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(pub Uuid);

impl FolderId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl ConnectionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub id: FolderId,
    pub name: String,
    #[serde(default)]
    pub parent: Option<FolderId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Authentication {
    #[default]
    SqlLogin,
    /// Microsoft Entra ID with MFA: Graft signs in through the browser and connects with an
    /// access token. `user` is then the account to suggest at sign-in, and may be empty.
    EntraId {
        #[serde(default)]
        tenant: Option<String>,
    },
    /// An ADO.NET connection string, such as `Server=localhost,1433;Database=Tmly;User Id=sa;
    /// Password=…;TrustServerCertificate=True`. It holds the password, so it's kept like one: in
    /// the system keychain, or asked for each session. `server` and `database` only show where
    /// it points.
    ConnectionString,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: ConnectionId,
    pub name: String,
    #[serde(default)]
    pub folder: Option<FolderId>,
    /// Accepts `host`, `host,port` and `host\instance`, like SQL Server tools do.
    pub server: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub authentication: Authentication,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub save_password: bool,
    #[serde(default = "default_encrypt")]
    pub encrypt: bool,
    #[serde(default)]
    pub trust_server_certificate: bool,
}

fn default_encrypt() -> bool {
    true
}

/// Where a connection string points, for showing it: its server and database, under any of the
/// key names SQL Server accepts.
pub fn connection_string_target(connection_string: &str) -> (Option<String>, Option<String>) {
    let mut server = None;
    let mut database = None;
    for part in connection_string.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = value
            .trim()
            .trim_matches(|c| c == '"' || c == '\'' || c == '{' || c == '}');
        if value.is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "server" | "data source" | "address" | "addr" | "network address" => {
                server = Some(value.to_string())
            }
            "database" | "initial catalog" => database = Some(value.to_string()),
            _ => {}
        }
    }
    (server, database)
}

impl ConnectionProfile {
    pub fn target_description(&self) -> String {
        let mut description = self.server.clone();
        if let Some(port) = self.port {
            description.push_str(&format!(":{port}"));
        }
        if let Some(database) = self
            .database
            .as_ref()
            .filter(|database| !database.is_empty())
        {
            description.push_str(" / ");
            description.push_str(database);
        }
        description
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TreeEntry {
    Folder(FolderId),
    Connection(ConnectionId),
}

#[derive(Default, Serialize, Deserialize)]
struct StoredConnections {
    #[serde(default)]
    folders: Vec<Folder>,
    #[serde(default)]
    connections: Vec<ConnectionProfile>,
}

pub struct ConnectionStore {
    folders: Vec<Folder>,
    connections: Vec<ConnectionProfile>,
    fs: Arc<dyn Fs>,
    path: PathBuf,
    loaded: bool,
    error: Option<SharedString>,
    save_task: Option<Task<()>>,
    _watch_task: Task<()>,
}

struct GlobalConnectionStore(Entity<ConnectionStore>);

impl Global for GlobalConnectionStore {}

pub fn connections_file_path() -> PathBuf {
    paths::config_dir().join("mssql_connections.json")
}

impl ConnectionStore {
    pub fn init(cx: &mut App) {
        let fs = <dyn Fs>::global(cx);
        let store = cx.new(|cx| Self::new(fs, connections_file_path(), cx));
        cx.set_global(GlobalConnectionStore(store));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalConnectionStore>().0.clone()
    }

    /// Loads the file, then reloads it whenever it changes on disk, so connections that an agent
    /// or another program writes there show up without a restart.
    pub fn new(fs: Arc<dyn Fs>, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let watch_task = cx.spawn({
            let fs = fs.clone();
            let path = path.clone();
            async move |this, cx| {
                let result = load_connections(fs.clone(), path.clone()).await;
                if this
                    .update(cx, |this, cx| this.apply_loaded(result, cx))
                    .is_err()
                {
                    return;
                }
                // Watching the folder instead of the file also catches a file that doesn't exist
                // yet and editors or scripts that replace the file instead of writing into it.
                let Some(folder) = path.parent() else {
                    return;
                };
                let (events, _watcher) = fs.watch(folder, Duration::from_millis(100)).await;
                futures::pin_mut!(events);
                while let Some(events) = events.next().await {
                    if !events.iter().any(|event| event.path == path) {
                        continue;
                    }
                    let result = load_connections(fs.clone(), path.clone()).await;
                    if this
                        .update(cx, |this, cx| this.apply_loaded(result, cx))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });

        Self {
            folders: Vec::new(),
            connections: Vec::new(),
            fs,
            path,
            loaded: false,
            error: None,
            save_task: None,
            _watch_task: watch_task,
        }
    }

    /// Reads the file again now, for the panel's Reload button.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let fs = self.fs.clone();
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let result = load_connections(fs, path).await;
            this.update(cx, |this, cx| this.apply_loaded(result, cx))
                .ok();
        })
        .detach();
    }

    fn apply_loaded(&mut self, result: Result<StoredConnections>, cx: &mut Context<Self>) {
        match result {
            Ok(stored) => {
                self.folders = stored.folders;
                self.connections = stored.connections;
                self.loaded = true;
                self.error = None;
            }
            // Keep what was shown, but stop saving until the file reads again, so a half-written
            // or broken file isn't overwritten with the old list.
            Err(error) => {
                log::error!("failed to load SQL Server connections: {error:#}");
                self.error = Some(format!("Could not load connections: {error:#}").into());
            }
        }
        cx.notify();
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn connection(&self, id: ConnectionId) -> Option<&ConnectionProfile> {
        self.connections
            .iter()
            .find(|connection| connection.id == id)
    }

    pub fn folder(&self, id: FolderId) -> Option<&Folder> {
        self.folders.iter().find(|folder| folder.id == id)
    }

    pub fn connections(&self) -> &[ConnectionProfile] {
        &self.connections
    }

    pub fn child_folders(&self, parent: Option<FolderId>) -> Vec<&Folder> {
        let mut folders = self
            .folders
            .iter()
            .filter(|folder| folder.parent == parent)
            .collect::<Vec<_>>();
        folders.sort_by_key(|folder| folder.name.to_lowercase());
        folders
    }

    pub fn child_connections(&self, folder: Option<FolderId>) -> Vec<&ConnectionProfile> {
        let mut connections = self
            .connections
            .iter()
            .filter(|connection| connection.folder == folder)
            .collect::<Vec<_>>();
        connections.sort_by_key(|connection| connection.name.to_lowercase());
        connections
    }

    pub fn folder_path(&self, id: Option<FolderId>) -> String {
        let mut names = Vec::new();
        let mut visited = HashSet::default();
        let mut current = id;
        while let Some(folder_id) = current {
            if !visited.insert(folder_id) {
                break;
            }
            let Some(folder) = self.folder(folder_id) else {
                break;
            };
            names.push(folder.name.as_str());
            current = folder.parent;
        }
        names.reverse();
        names.join(" / ")
    }

    pub fn add_folder(
        &mut self,
        name: String,
        parent: Option<FolderId>,
        cx: &mut Context<Self>,
    ) -> Result<FolderId> {
        self.ensure_writable()?;
        let name = validated_name(name)?;
        if let Some(parent) = parent {
            self.folder(parent)
                .context("parent folder no longer exists")?;
        }
        let id = FolderId::new();
        self.folders.push(Folder { id, name, parent });
        self.save(cx);
        Ok(id)
    }

    pub fn rename_folder(
        &mut self,
        id: FolderId,
        name: String,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_writable()?;
        let name = validated_name(name)?;
        let folder = self
            .folders
            .iter_mut()
            .find(|folder| folder.id == id)
            .context("folder no longer exists")?;
        folder.name = name;
        self.save(cx);
        Ok(())
    }

    /// Removes the folder with every folder and connection inside it, and returns the removed
    /// connections so the caller can delete their saved passwords.
    pub fn delete_folder(
        &mut self,
        id: FolderId,
        cx: &mut Context<Self>,
    ) -> Result<Vec<ConnectionId>> {
        self.ensure_writable()?;
        let removed_folders = self.folder_and_descendants(id);
        let removed_connections = self
            .connections
            .iter()
            .filter(|connection| {
                connection
                    .folder
                    .is_some_and(|folder| removed_folders.contains(&folder))
            })
            .map(|connection| connection.id)
            .collect::<Vec<_>>();
        self.folders
            .retain(|folder| !removed_folders.contains(&folder.id));
        self.connections
            .retain(|connection| !removed_connections.contains(&connection.id));
        self.save(cx);
        Ok(removed_connections)
    }

    pub fn upsert_connection(
        &mut self,
        profile: ConnectionProfile,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_writable()?;
        if let Some(folder) = profile.folder {
            self.folder(folder).context("folder no longer exists")?;
        }
        match self
            .connections
            .iter_mut()
            .find(|connection| connection.id == profile.id)
        {
            Some(existing) => *existing = profile,
            None => self.connections.push(profile),
        }
        self.save(cx);
        Ok(())
    }

    pub fn delete_connection(&mut self, id: ConnectionId, cx: &mut Context<Self>) -> Result<()> {
        self.ensure_writable()?;
        self.connections.retain(|connection| connection.id != id);
        self.save(cx);
        Ok(())
    }

    pub fn move_entry(
        &mut self,
        entry: TreeEntry,
        target: Option<FolderId>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_writable()?;
        if let Some(target) = target {
            self.folder(target)
                .context("target folder no longer exists")?;
        }
        match entry {
            TreeEntry::Connection(id) => {
                let connection = self
                    .connections
                    .iter_mut()
                    .find(|connection| connection.id == id)
                    .context("connection no longer exists")?;
                connection.folder = target;
            }
            TreeEntry::Folder(id) => {
                if let Some(target) = target
                    && self.folder_and_descendants(id).contains(&target)
                {
                    return Err(anyhow!("a folder cannot move into itself"));
                }
                let folder = self
                    .folders
                    .iter_mut()
                    .find(|folder| folder.id == id)
                    .context("folder no longer exists")?;
                folder.parent = target;
            }
        }
        self.save(cx);
        Ok(())
    }

    fn folder_and_descendants(&self, id: FolderId) -> HashSet<FolderId> {
        let mut result = HashSet::default();
        let mut pending = vec![id];
        while let Some(folder_id) = pending.pop() {
            if !result.insert(folder_id) {
                continue;
            }
            pending.extend(
                self.folders
                    .iter()
                    .filter(|folder| folder.parent == Some(folder_id))
                    .map(|folder| folder.id),
            );
        }
        result
    }

    /// A failed load leaves the store empty: saving then would overwrite the user's file.
    fn ensure_writable(&self) -> Result<()> {
        if let Some(error) = &self.error {
            return Err(anyhow!("{error}"));
        }
        if !self.loaded {
            return Err(anyhow!("connections are still loading"));
        }
        Ok(())
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let stored = StoredConnections {
            folders: self.folders.clone(),
            connections: self.connections.clone(),
        };
        let fs = self.fs.clone();
        let path = self.path.clone();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let text = serde_json::to_string_pretty(&stored)?;
                if let Some(parent) = path.parent() {
                    fs.create_dir(parent).await?;
                }
                fs.atomic_write(path, text).await
            }
            .await;
            if let Err(error) = result {
                log::error!("failed to save SQL Server connections: {error:#}");
                this.update(cx, |this, cx| {
                    this.error = Some(format!("Could not save connections: {error:#}").into());
                    cx.notify();
                })
                .ok();
            }
        }));
    }
}

fn validated_name(name: String) -> Result<String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(anyhow!("the name cannot be empty"));
    }
    Ok(name)
}

async fn load_connections(fs: Arc<dyn Fs>, path: PathBuf) -> Result<StoredConnections> {
    if !fs.is_file(&path).await {
        return Ok(StoredConnections::default());
    }
    let text = fs.load(&path).await?;
    if text.trim().is_empty() {
        return Ok(StoredConnections::default());
    }
    serde_json::from_str(&text).with_context(|| format!("invalid JSON in {}", path.display()))
}

fn credentials_url(id: ConnectionId) -> String {
    format!("mssql://connection/{}", id.0)
}

pub fn read_password(id: ConnectionId, cx: &App) -> Task<Result<Option<String>>> {
    let provider = zed_credentials_provider::global(cx);
    cx.spawn(async move |cx| {
        let url = credentials_url(id);
        let Some((_, password)) = provider.read_credentials(&url, cx).await? else {
            return Ok(None);
        };
        Ok(Some(
            String::from_utf8(password).context("saved password is not valid UTF-8")?,
        ))
    })
}

pub fn write_password(
    id: ConnectionId,
    user: String,
    password: String,
    cx: &App,
) -> Task<Result<()>> {
    let provider = zed_credentials_provider::global(cx);
    cx.spawn(async move |cx| {
        let url = credentials_url(id);
        provider
            .write_credentials(&url, &user, password.as_bytes(), cx)
            .await
    })
}

pub fn delete_password(id: ConnectionId, cx: &App) -> Task<Result<()>> {
    let provider = zed_credentials_provider::global(cx);
    cx.spawn(async move |cx| {
        let url = credentials_url(id);
        provider.delete_credentials(&url, cx).await
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;

    fn profile(name: &str, folder: Option<FolderId>) -> ConnectionProfile {
        ConnectionProfile {
            id: ConnectionId::new(),
            name: name.to_string(),
            folder,
            server: "localhost".to_string(),
            port: None,
            database: None,
            authentication: Authentication::SqlLogin,
            user: "sa".to_string(),
            save_password: false,
            encrypt: true,
            trust_server_certificate: false,
        }
    }

    #[gpui::test]
    async fn test_folders_and_connections_round_trip(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let path = PathBuf::from("/config/mssql_connections.json");
        let store = cx.new(|cx| ConnectionStore::new(fs.clone(), path.clone(), cx));
        cx.run_until_parked();

        let (production, nested, connection) = store
            .update(cx, |store, cx| {
                let production = store.add_folder("Production".into(), None, cx)?;
                let nested = store.add_folder("Reports".into(), Some(production), cx)?;
                let connection = profile("Main", Some(nested));
                store.upsert_connection(connection.clone(), cx)?;
                anyhow::Ok((production, nested, connection))
            })
            .expect("store mutations succeed");
        cx.run_until_parked();

        let reloaded = cx.new(|cx| ConnectionStore::new(fs.clone(), path.clone(), cx));
        cx.run_until_parked();
        reloaded.read_with(cx, |store, _| {
            assert!(store.is_loaded());
            assert_eq!(store.connection(connection.id), Some(&connection));
            assert_eq!(store.folder_path(Some(nested)), "Production / Reports");
            assert_eq!(store.child_folders(Some(production)).len(), 1);
        });

        let removed = store
            .update(cx, |store, cx| store.delete_folder(production, cx))
            .expect("delete succeeds");
        assert_eq!(removed, vec![connection.id]);
        store.read_with(cx, |store, _| {
            assert!(store.connections().is_empty());
            assert!(store.child_folders(None).is_empty());
        });
    }

    #[gpui::test]
    async fn test_folder_cannot_move_into_descendant(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let store = cx.new(|cx| {
            ConnectionStore::new(fs.clone(), PathBuf::from("/config/connections.json"), cx)
        });
        cx.run_until_parked();

        store
            .update(cx, |store, cx| {
                let outer = store.add_folder("Outer".into(), None, cx)?;
                let inner = store.add_folder("Inner".into(), Some(outer), cx)?;
                assert!(
                    store
                        .move_entry(TreeEntry::Folder(outer), Some(inner), cx)
                        .is_err()
                );
                assert!(
                    store
                        .move_entry(TreeEntry::Folder(outer), Some(outer), cx)
                        .is_err()
                );
                store.move_entry(TreeEntry::Folder(inner), None, cx)?;
                assert_eq!(store.child_folders(None).len(), 2);
                anyhow::Ok(())
            })
            .expect("moves behave");
    }

    #[test]
    fn test_connection_string_target() {
        assert_eq!(
            connection_string_target(
                "Data Source=localhost,1433; Initial Catalog=Tmly ;User Id=sa;Password=a=b"
            ),
            (Some("localhost,1433".into()), Some("Tmly".into()))
        );
        assert_eq!(
            connection_string_target("server='.\\SQLEXPRESS';Database=\"Main\""),
            (Some(".\\SQLEXPRESS".into()), Some("Main".into()))
        );
        assert_eq!(connection_string_target("User Id=sa"), (None, None));
    }

    #[gpui::test]
    async fn test_reloads_when_the_file_changes(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let path = PathBuf::from("/config/mssql_connections.json");
        fs.insert_tree("/config", serde_json::json!({})).await;
        let store = cx.new(|cx| ConnectionStore::new(fs.clone(), path.clone(), cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| assert!(store.connections().is_empty()));

        let connection = profile("Written by an agent", None);
        let text = serde_json::to_string(&StoredConnections {
            folders: Vec::new(),
            connections: vec![connection.clone()],
        })
        .expect("serializes");
        fs.insert_file(&path, text.into_bytes()).await;
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert_eq!(store.connection(connection.id), Some(&connection));
        });

        fs.insert_file(&path, b"{ half written".to_vec()).await;
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        store.update(cx, |store, cx| {
            assert_eq!(store.connections().len(), 1, "a broken file keeps the list");
            assert!(store.add_folder("New".into(), None, cx).is_err());
        });
        assert_eq!(
            fs.load(&path).await.expect("file exists"),
            "{ half written",
            "nothing overwrites a broken file"
        );
    }

    #[gpui::test]
    async fn test_invalid_file_blocks_saving(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let path = PathBuf::from("/config/mssql_connections.json");
        fs.insert_tree("/config", serde_json::json!({})).await;
        fs.insert_file(&path, b"{ not json".to_vec()).await;
        let store = cx.new(|cx| ConnectionStore::new(fs.clone(), path.clone(), cx));
        cx.run_until_parked();

        store.update(cx, |store, cx| {
            assert!(store.error().is_some());
            assert!(store.add_folder("New".into(), None, cx).is_err());
        });
        let text = fs.load(&path).await.expect("file still exists");
        assert_eq!(text, "{ not json");
    }
}
