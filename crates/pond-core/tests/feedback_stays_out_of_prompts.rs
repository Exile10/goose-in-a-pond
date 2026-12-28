//! Members' votes, and whether their tools worked, are collected and shown back to them, nothing
//! more: reading them anywhere else would let them steer what the model is told. A source scan,
//! since every prompt-building path can reach the port, and an adapter can reach the tables.

use std::collections::BTreeSet;
use std::path::Path;

/// The call form: the bare name also appears in prose.
const READ_CALL: &str = "votes_by(";

/// The port, its adapters, and the one real caller: the history handler, which reaches no model.
const READERS: &[&str] = &[
    "crates/pond-core/src/user_data/ports/session_storage.rs",
    "crates/pond-core/src/user_data/mocks/mock_session.rs",
    "crates/pond-infra/src/sqlite_session_storage.rs",
    "crates/pond-api/src/routes.rs",
];

const TABLES: &[&str] = &["answer_votes", "tool_outcomes"];

/// The storage behind the port, and the removal of a member, which deletes their rows. A `DELETE`
/// reads the same as a `SELECT` here, so both are listed.
const SQL_FILES: &[&str] = &[
    "crates/pond-infra/src/sqlite_session_storage.rs",
    "crates/pond-infra/src/sqlite_profile.rs",
];

/// Below this the walk has broken, not the tree shrunk.
const FLOOR_FILES: usize = 300;

/// Whether the source has SQL reading or deleting from one of the tables. A line break inside a
/// statement, with its trailing backslash, counts as a space.
fn has_sql_on_the_tables(source: &str) -> bool {
    let words = source.replace('\\', " ").to_lowercase();
    let words: Vec<&str> = words.split_whitespace().collect();
    words.windows(2).any(|pair| {
        let keyword = pair[0].trim_start_matches(|c: char| !c.is_alphanumeric());
        let table = pair[1].trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
        matches!(keyword, "from" | "join") && TABLES.contains(&table)
    })
}

#[derive(Default)]
struct Found {
    files: usize,
    readers: BTreeSet<String>,
    sql: BTreeSet<String>,
}

fn collect(dir: &Path, root: &Path, found: &mut Found) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if !matches!(name.as_str(), "target" | "tests") && !name.starts_with('.') {
                collect(&path, root, found);
            }
        } else if name.ends_with(".rs") {
            found.files += 1;
            let source = std::fs::read_to_string(&path).unwrap();
            let relative = path.strip_prefix(root).unwrap();
            let relative = relative.to_string_lossy().replace('\\', "/");
            if source.contains(READ_CALL) {
                found.readers.insert(relative.clone());
            }
            if has_sql_on_the_tables(&source) {
                found.sql.insert(relative);
            }
        }
    }
}

fn scan() -> Found {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let mut found = Found::default();
    collect(&root.join("crates"), root, &mut found);
    let files = found.files;
    assert!(files >= FLOOR_FILES, "only {files} files were scanned");
    found
}

fn listed(files: &[&str]) -> BTreeSet<String> {
    files.iter().map(|f| f.to_string()).collect()
}

#[test]
fn votes_are_read_only_by_the_history_handler() {
    assert_eq!(
        scan().readers,
        listed(READERS),
        "votes must reach only the member who cast them. A new reader needs its reason here; a \
         missing one means the call was renamed and this scan finds nothing"
    );
}

#[test]
fn only_the_storage_layer_has_sql_on_the_two_tables() {
    assert_eq!(
        scan().sql,
        listed(SQL_FILES),
        "a query of its own goes round the port, and could feed votes or tool outcomes to a \
         prompt. A new file needs its reason here"
    );
}

/// Vacuity control for the scan above: the forms a query is written in, and what is not one.
#[test]
fn the_sql_scan_sees_a_query_however_it_is_laid_out() {
    for query in [
        "\"SELECT tool FROM tool_outcomes WHERE worked = 0\"",
        "\"SELECT m.id FROM session_messages m JOIN answer_votes v ON v.message_id = m.id\"",
        "\"SELECT liked \\\n         FROM \\\n         answer_votes\"",
        "\"select count(*) from tool_outcomes\"",
        "\"SELECT (SELECT COUNT(*) FROM answer_votes)\"",
    ] {
        assert!(has_sql_on_the_tables(query), "{query}");
    }
    for other in [
        "\"INSERT INTO tool_outcomes (message_id) VALUES (?)\"",
        "\"SELECT id FROM session_messages\"",
        "service.note_tool_outcomes(tool_outcomes)",
    ] {
        assert!(!has_sql_on_the_tables(other), "{other}");
    }
}
