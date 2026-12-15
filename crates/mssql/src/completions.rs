use anyhow::Result;
use collections::{HashMap, HashSet};
use editor::{CompletionProvider, Editor};
use gpui::{Context, Entity, Task, Window};
use language::{Buffer, CodeLabel, ToOffset as _};
use project::{Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource};
use tiberius::QueryItem;

use crate::{QueryManager, query_runner::SqlClient};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    View,
}

#[derive(Clone, Debug)]
pub struct SchemaObject {
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
    pub columns: Vec<SchemaColumn>,
}

#[derive(Clone, Debug)]
pub struct SchemaColumn {
    pub name: String,
    pub data_type: String,
}

/// The tables, views and columns of one database, for completions.
#[derive(Clone, Debug, Default)]
pub struct SqlSchema {
    pub objects: Vec<SchemaObject>,
}

const SCHEMA_QUERY: &str = "\
SELECT s.name, o.name, o.type, c.name, t.name
FROM sys.objects AS o
JOIN sys.schemas AS s ON s.schema_id = o.schema_id
JOIN sys.columns AS c ON c.object_id = o.object_id
JOIN sys.types AS t ON t.user_type_id = c.user_type_id
WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0
ORDER BY s.name, o.name, c.column_id";

pub async fn load_schema(client: &mut SqlClient) -> Result<SqlSchema> {
    use futures::TryStreamExt as _;

    let mut stream = client.simple_query(SCHEMA_QUERY).await?;
    let mut objects: Vec<SchemaObject> = Vec::new();
    while let Some(item) = stream.try_next().await? {
        let QueryItem::Row(row) = item else {
            continue;
        };
        let text = |index: usize| -> String {
            row.get::<&str, _>(index)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let (schema, name, kind) = (text(0), text(1), text(2));
        let column = SchemaColumn {
            name: text(3),
            data_type: text(4),
        };
        match objects.last_mut() {
            Some(object) if object.schema == schema && object.name == name => {
                object.columns.push(column);
            }
            _ => objects.push(SchemaObject {
                schema,
                name,
                kind: if kind == "V" {
                    ObjectKind::View
                } else {
                    ObjectKind::Table
                },
                columns: vec![column],
            }),
        }
    }
    Ok(SqlSchema { objects })
}

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "EXISTS",
    "LIKE",
    "BETWEEN",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "CROSS",
    "APPLY",
    "ON",
    "AS",
    "GROUP",
    "BY",
    "ORDER",
    "HAVING",
    "TOP",
    "DISTINCT",
    "UNION",
    "ALL",
    "EXCEPT",
    "INTERSECT",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "MERGE",
    "OUTPUT",
    "WITH",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "ASC",
    "DESC",
    "OFFSET",
    "FETCH",
    "NEXT",
    "ROWS",
    "ONLY",
    "DECLARE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "TRANSACTION",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "CAST",
    "CONVERT",
    "COALESCE",
    "ISNULL",
    "GETDATE",
    "GETUTCDATE",
    "DATEADD",
    "DATEDIFF",
    "JSON_VALUE",
    "JSON_QUERY",
    "OPENJSON",
    "STRING_AGG",
    "NOLOCK",
];

#[derive(Clone, Debug, PartialEq)]
pub struct CompletionItem {
    pub text: String,
    pub detail: String,
}

fn strip_brackets(identifier: &str) -> &str {
    identifier.trim_start_matches('[').trim_end_matches(']')
}

fn is_identifier_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '[' | ']' | '@' | '#' | '$')
}

/// Finds `FROM`/`JOIN` table references and their aliases, case-insensitively.
fn table_references(script: &str) -> Vec<(String, Option<String>)> {
    let words = script
        .split(|character: char| {
            character.is_whitespace() || matches!(character, ',' | '(' | ')' | ';')
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let mut references = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index].to_ascii_uppercase();
        if (word == "FROM" || word == "JOIN")
            && let Some(table) = words.get(index + 1)
        {
            let mut alias_index = index + 2;
            if words
                .get(alias_index)
                .is_some_and(|word| word.eq_ignore_ascii_case("AS"))
            {
                alias_index += 1;
            }
            let alias = words
                .get(alias_index)
                .filter(|alias| {
                    alias.chars().all(is_identifier_char)
                        && !KEYWORDS
                            .iter()
                            .any(|keyword| keyword.eq_ignore_ascii_case(alias))
                })
                .map(|alias| strip_brackets(alias).to_string());
            references.push((table.to_string(), alias));
        }
        index += 1;
    }
    references
}

impl SqlSchema {
    fn find_object(&self, reference: &str) -> Option<&SchemaObject> {
        let parts = reference.split('.').map(strip_brackets).collect::<Vec<_>>();
        let (schema, name) = match parts.as_slice() {
            [.., schema, name] => (Some(*schema), *name),
            [name] => (None, *name),
            [] => return None,
        };
        self.objects.iter().find(|object| {
            object.name.eq_ignore_ascii_case(name)
                && schema.is_none_or(|schema| object.schema.eq_ignore_ascii_case(schema))
        })
    }
}

fn column_items(object: &SchemaObject) -> impl Iterator<Item = CompletionItem> + '_ {
    object.columns.iter().map(move |column| CompletionItem {
        text: column.name.clone(),
        detail: format!("{} · {}", column.data_type, object.name),
    })
}

fn object_item(object: &SchemaObject) -> CompletionItem {
    let kind = match object.kind {
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
    };
    CompletionItem {
        text: object.name.clone(),
        detail: format!("{} {kind}", object.schema),
    }
}

/// `qualifier` is the identifier before a `.` at the cursor, as in `g.` or `dbo.`.
pub fn completion_items(
    schema: Option<&SqlSchema>,
    qualifier: Option<&str>,
    script: &str,
) -> Vec<CompletionItem> {
    let references = table_references(script);
    if let Some(qualifier) = qualifier.map(strip_brackets) {
        let Some(schema) = schema else {
            return Vec::new();
        };
        let schema_objects = schema
            .objects
            .iter()
            .filter(|object| object.schema.eq_ignore_ascii_case(qualifier))
            .map(object_item)
            .collect::<Vec<_>>();
        if !schema_objects.is_empty() {
            return schema_objects;
        }
        let table = references
            .iter()
            .find(|(_, alias)| {
                alias
                    .as_deref()
                    .is_some_and(|alias| alias.eq_ignore_ascii_case(qualifier))
            })
            .map(|(table, _)| table.as_str())
            .unwrap_or(qualifier);
        return schema
            .find_object(table)
            .map(|object| column_items(object).collect())
            .unwrap_or_default();
    }

    let mut items = KEYWORDS
        .iter()
        .map(|keyword| CompletionItem {
            text: keyword.to_string(),
            detail: "keyword".to_string(),
        })
        .collect::<Vec<_>>();
    if let Some(schema) = schema {
        let mut seen_schemas = HashSet::default();
        for object in &schema.objects {
            if seen_schemas.insert(object.schema.to_lowercase()) {
                items.push(CompletionItem {
                    text: object.schema.clone(),
                    detail: "schema".to_string(),
                });
            }
            items.push(object_item(object));
        }
        let mut seen_columns = HashMap::default();
        for (table, _) in &references {
            if let Some(object) = schema.find_object(table) {
                for item in column_items(object) {
                    seen_columns.entry(item.text.to_lowercase()).or_insert(item);
                }
            }
        }
        items.extend(seen_columns.into_values());
    }
    items
}

pub struct SqlCompletionProvider;

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: language::Anchor,
        _trigger: editor::CompletionContext,
        _window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Vec<CompletionResponse>>> {
        let schema = QueryManager::global(cx)
            .read(cx)
            .schema_for_editor(cx.entity_id());
        let buffer = buffer.read(cx);
        let snapshot = buffer.text_snapshot();
        let offset = buffer_position.to_offset(&snapshot);
        let word_length = snapshot
            .reversed_chars_at(offset)
            .take_while(|character| is_identifier_char(*character))
            .map(char::len_utf8)
            .sum::<usize>();
        let word_start = offset - word_length;
        let qualifier = snapshot
            .reversed_chars_at(word_start)
            .next()
            .filter(|character| *character == '.')
            .map(|_| {
                let qualifier_length = snapshot
                    .reversed_chars_at(word_start - 1)
                    .take_while(|character| is_identifier_char(*character))
                    .map(char::len_utf8)
                    .sum::<usize>();
                snapshot
                    .text_for_range(word_start - 1 - qualifier_length..word_start - 1)
                    .collect::<String>()
            });
        let script = snapshot.text();
        let replace_range = snapshot.anchor_before(word_start)..buffer_position;

        let completions = completion_items(schema.as_deref(), qualifier.as_deref(), &script)
            .into_iter()
            .map(|item| {
                let label_text = format!("{}  {}", item.text, item.detail);
                Completion {
                    replace_range: replace_range.clone(),
                    label: CodeLabel::new(label_text, 0..item.text.len(), Vec::new()),
                    new_text: item.text,
                    documentation: None,
                    source: CompletionSource::Custom,
                    icon_path: None,
                    icon_color: None,
                    match_start: None,
                    snippet_deduplication_key: None,
                    insert_text_mode: None,
                    confirm: None,
                    group: None,
                }
            })
            .collect();
        Task::ready(Ok(vec![CompletionResponse {
            completions,
            display_options: CompletionDisplayOptions {
                dynamic_width: true,
            },
            is_incomplete: false,
        }]))
    }

    fn is_completion_trigger(
        &self,
        _buffer: &Entity<Buffer>,
        _position: language::Anchor,
        text: &str,
        _trigger_in_words: bool,
        _cx: &mut Context<Editor>,
    ) -> bool {
        text.chars()
            .last()
            .is_some_and(|character| is_identifier_char(character) || character == '.')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> SqlSchema {
        let column = |name: &str| SchemaColumn {
            name: name.to_string(),
            data_type: "int".to_string(),
        };
        SqlSchema {
            objects: vec![
                SchemaObject {
                    schema: "dbo".into(),
                    name: "TmlyGroup".into(),
                    kind: ObjectKind::Table,
                    columns: vec![column("Id"), column("Name")],
                },
                SchemaObject {
                    schema: "audit".into(),
                    name: "Event".into(),
                    kind: ObjectKind::View,
                    columns: vec![column("EventId")],
                },
            ],
        }
    }

    fn texts(items: Vec<CompletionItem>) -> Vec<String> {
        let mut texts = items.into_iter().map(|item| item.text).collect::<Vec<_>>();
        texts.sort();
        texts
    }

    #[test]
    fn test_alias_and_table_columns() {
        let schema = schema();
        let script = "SELECT g. FROM dbo.TmlyGroup AS g JOIN [audit].[Event] e ON 1 = 1";
        assert_eq!(
            texts(completion_items(Some(&schema), Some("g"), script)),
            ["Id", "Name"]
        );
        assert_eq!(
            texts(completion_items(Some(&schema), Some("e"), script)),
            ["EventId"]
        );
        assert_eq!(
            texts(completion_items(Some(&schema), Some("TmlyGroup"), script)),
            ["Id", "Name"]
        );
        assert_eq!(
            texts(completion_items(Some(&schema), Some("dbo"), script)),
            ["TmlyGroup"]
        );
    }

    #[test]
    fn test_unqualified_items_include_tables_and_referenced_columns() {
        let schema = schema();
        let items = texts(completion_items(
            Some(&schema),
            None,
            "SELECT  FROM TmlyGroup",
        ));
        for expected in ["SELECT", "TmlyGroup", "Event", "dbo", "Id", "Name"] {
            assert!(items.iter().any(|item| item == expected), "{expected}");
        }
        assert!(!items.iter().any(|item| item == "EventId"));
        assert!(texts(completion_items(None, Some("g"), "")).is_empty());
    }
}
