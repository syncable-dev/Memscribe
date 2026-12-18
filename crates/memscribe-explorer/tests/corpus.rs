//! The explorer must resolve every link the real pipeline draws: across the
//! fixture corpus, each binding endpoint that names a decision, conversation or
//! edit has to point at a node the catalog lists.

use memscribe_core::{PreparedNode, SourceKind};
use memscribe_explorer::catalog::Catalog;
use memscribe_testkit::{golden::fixtures_dir, prepare_nodes};
use std::path::{Path, PathBuf};

const LINKABLE_KINDS: [&str; 3] = ["decision:", "conversation:", "episode:"];

fn transcripts_of(tool: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(versions) = std::fs::read_dir(fixtures_dir().join(tool)) else {
        return files;
    };
    for version in versions.flatten() {
        let Ok(cases) = std::fs::read_dir(version.path()) else {
            continue;
        };
        files.extend(
            cases
                .flatten()
                .map(|case| case.path())
                .filter(|p| p.extension().is_some_and(|e| e == "jsonl")),
        );
    }
    files.sort();
    files
}

fn nodes_of(tool: SourceKind, path: &Path) -> Vec<PreparedNode> {
    let bytes = std::fs::read(path).expect("fixture is readable");
    prepare_nodes(tool, &bytes, path)
}

fn unresolved_links(catalog: &Catalog) -> Vec<String> {
    catalog
        .bindings()
        .iter()
        .flat_map(|b| [b.from.as_str(), b.to.as_str()])
        .filter(|id| LINKABLE_KINDS.iter().any(|kind| id.starts_with(kind)))
        .filter(|id| catalog.find(id).is_none())
        .map(str::to_string)
        .collect()
}

#[test]
fn every_link_in_the_fixture_corpus_resolves() {
    let tools = [
        SourceKind::ClaudeCode,
        SourceKind::Codex,
        SourceKind::Gemini,
        SourceKind::Otel,
    ];
    let mut checked = 0;
    for tool in tools {
        for path in transcripts_of(tool.as_str()) {
            let catalog = Catalog::build(nodes_of(tool, &path));
            let missing = unresolved_links(&catalog);
            assert!(
                missing.is_empty(),
                "{}: unresolved {missing:?}",
                path.display()
            );
            checked += catalog.bindings().len();
        }
    }
    assert!(checked > 0, "the corpus held no bindings to check");
}

#[test]
fn one_store_holding_many_sessions_still_resolves_every_link() {
    let mut nodes = Vec::new();
    for tool in [SourceKind::ClaudeCode, SourceKind::Codex] {
        for path in transcripts_of(tool.as_str()) {
            nodes.extend(nodes_of(tool, &path));
        }
    }

    let catalog = Catalog::build(nodes);

    assert_eq!(unresolved_links(&catalog), Vec::<String>::new());
    assert!(catalog.sessions().len() > 1);
}
