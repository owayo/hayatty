use std::{fmt::Write, fs, path::Path};

#[test]
fn decision_index_matches_headings() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/adr/12-decisions.md");
    let document = fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    let (_, decisions) = document.split_once("\n## 一覧\n\n").unwrap();
    let mut sections = decisions.split("\n## ADR-");
    let index = sections.next().unwrap().trim_end();
    let mut expected = String::from("| 番号 | 決めたこと | 状態 |\n|---|---|---|\n");
    for (i, section) in sections.enumerate() {
        let mut lines = section.lines();
        let (number, title) = lines.next().unwrap().split_once(' ').unwrap();
        assert_eq!(
            number,
            format!("{:02}", i + 1),
            "ADR numbers must be consecutive"
        );
        let status = lines
            .find(|line| !line.trim().is_empty())
            .and_then(|line| line.strip_prefix("**状態**: "))
            .map_or("決定", |line| line.split('。').next().unwrap());
        writeln!(expected, "| ADR-{number} | {title} | {status} |").unwrap();
    }
    assert!(
        index == expected.trim_end(),
        "Replace the index in docs/adr/12-decisions.md with:\n\n{expected}"
    );
}
