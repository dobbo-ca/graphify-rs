//! SQL (`.sql`) as upstream 0.9.133 `extractors/sql.py`; D-970.

use std::collections::{BTreeSet, HashMap};

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    resolve(&results, &names, 1)
}

/// The edges other than the file's `contains`, as `source -relation-> target`, by label.
fn edges(ext: &Extraction) -> BTreeSet<String> {
    let labels: HashMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let label = |id: &str| labels.get(id).map_or(id.to_string(), |l| l.to_string());
    ext.edges
        .iter()
        .filter(|e| !(e.relation.as_str() == "contains" && label(&e.source).ends_with(".sql")))
        .map(|e| {
            format!(
                "{} -{}-> {}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target)
            )
        })
        .collect()
}

fn labels(ext: &Extraction) -> BTreeSet<String> {
    ext.nodes.iter().map(|n| n.label.to_string()).collect()
}

fn set(want: &[&str]) -> BTreeSet<String> {
    want.iter().map(|w| w.to_string()).collect()
}

#[test]
fn sql_tables_views_routines_triggers_indexes() {
    let src = r#"BEGIN;
CREATE TABLE organizations (id SERIAL PRIMARY KEY);
CREATE TABLE users (
  id SERIAL PRIMARY KEY,
  org_id INT REFERENCES organizations(id)
);
ALTER TABLE users ADD CONSTRAINT fk FOREIGN KEY (id) REFERENCES accounts(id);
CREATE VIEW active_users AS
  WITH recent AS (SELECT * FROM logins)
  SELECT * FROM users JOIN recent ON 1 = 1;
CREATE FUNCTION log_it() RETURNS trigger AS $$ BEGIN RETURN NEW; END; $$ LANGUAGE plpgsql;
CREATE TRIGGER audit AFTER INSERT ON users FOR EACH ROW EXECUTE FUNCTION log_it();
CREATE INDEX users_org ON users (org_id);
COMMIT;
"#;
    let ext = run(&[("db/schema.sql", src)]);
    assert_eq!(
        edges(&ext),
        set(&[
            "users -references-> organizations",
            "users -references-> accounts",
            "active_users -reads_from-> users",
            "active_users -reads_from-> logins",
            "audit -triggers-> users",
            "audit -executes-> log_it()",
            "users_org -indexes-> users",
        ]),
    );
}

#[test]
fn sql_recovery_reads_the_body_the_grammar_cannot() {
    let src = r#"-- CREATE PROCEDURE ghost AS SELECT 1
CREATE PROCEDURE [dbo].[usp_Load] @id INT
AS
BEGIN
    SELECT 'CREATE PROC fake' FROM [dbo].[Orders] o, dbo.Lines;
    UPDATE o SET x = 1 FROM dbo.Orders o;
    INSERT INTO #tmp SELECT * FROM @ids;
    DELETE FROM dbo.Stale WHERE id = @id;
END
GO
CREATE OR REPLACE PACKAGE BODY billing IS
  PROCEDURE charge IS BEGIN INSERT INTO invoices VALUES (1); END charge;
END billing;
/
"#;
    let ext = run(&[("p.sql", src)]);
    let got = labels(&ext);
    assert!(
        !got.contains("ghost()") && !got.contains("fake()"),
        "{got:?}"
    );
    let got = edges(&ext);
    for want in [
        "dbo.usp_Load() -reads_from-> dbo.Orders",
        "dbo.usp_Load() -reads_from-> dbo.Lines",
        "dbo.usp_Load() -writes_to-> dbo.Orders",
        "dbo.usp_Load() -writes_to-> dbo.Stale",
        "billing -contains-> billing.charge()",
        "billing.charge() -writes_to-> invoices",
    ] {
        assert!(got.contains(want), "missing {want}: {got:#?}");
    }
    assert!(!got.iter().any(|e| e.contains("#tmp") || e.contains("@ids")));
}

/// Upstream `test_sql_cross_file_tables.py`.
#[test]
fn sql_names_bind_across_files() {
    let view = "CREATE VIEW dbo.VA AS SELECT id FROM dbo.Orders;\n";
    let other = "CREATE VIEW dbo.VB AS SELECT id FROM [dbo].[Orders];\n";
    let table = "CREATE TABLE [dbo].[Orders] (id INT);\n";

    let ext = run(&[("t.sql", table), ("a.sql", view), ("b.sql", other)]);
    let targets: BTreeSet<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "reads_from")
        .map(|e| e.target.as_str())
        .collect();
    let defined: BTreeSet<&str> = ext
        .nodes
        .iter()
        .filter(|n| n.label == "dbo.Orders")
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(targets, defined);
    assert_eq!(defined.len(), 1);

    // Undefined: one node, never a class of another language.
    let ext = run(&[
        ("a.sql", view),
        ("b.sql", other),
        ("m.py", "class Orders:\n    pass\n"),
    ]);
    let ids: BTreeSet<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "reads_from")
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(ids, BTreeSet::from(["dbo_orders"]));
}

/// D-971: upstream gives `a()` the tables of `b()` too, and `one` the references of `two`.
#[test]
fn test_statements_on_one_line_end_each_other() {
    let ext = run(&[(
        "a.sql",
        "CREATE PROCEDURE a @x INT AS SELECT * FROM t1; CREATE PROCEDURE b @x INT AS SELECT * FROM t2;\n",
    )]);
    assert_eq!(
        edges(&ext),
        set(&["a() -reads_from-> t1", "b() -reads_from-> t2"])
    );
    let ext = run(&[(
        "a.sql",
        "CREATE TABLE one (id int); CREATE TABLE two (id int REFERENCES one(id));\n",
    )]);
    assert_eq!(edges(&ext), set(&["two -references-> one"]));
}

/// Python's `\s`, `\b` and offsets know all of Unicode.
#[test]
fn test_scan_of_text_that_is_not_ascii() {
    let gap = "\u{8868}".repeat(90);
    let src = format!(
        "CREATE PROCEDURE\u{a0}p @x INT AS\n\
         SELECT EXTRACT(year {gap} FROM d) FROM\u{3000}t1;\n\
         SELECT \u{e9}FROM t2;\n\
         UPDATE t3\u{a0}SET x = 1\n"
    );
    let ext = run(&[("a.sql", &src)]);
    assert_eq!(
        edges(&ext),
        set(&["p() -reads_from-> t1", "p() -writes_to-> t3"])
    );
}

/// An END inside the header of `b` closes it before its body starts.
#[test]
fn test_package_member_that_ends_in_its_header() {
    let ext = run(&[(
        "a.sql",
        "CREATE PACKAGE BODY k IS\n FUNCTION b(x int)END RETURN int IS BEGIN DELETE FROM t; END;\nEND;\n",
    )]);
    assert!(labels(&ext).contains("k.b()"));
}

/// `_`, `$$`, a missing name and the grammar's `""` of `"""b"` would all take the file's id.
#[test]
fn test_names_an_id_cannot_hold() {
    let ext = run(&[(
        "a.sql",
        "CREATE FUNCTION \"\"\"b\"() RETURNS INT AS $$ SELECT 1 $$ LANGUAGE sql;\n\
         CREATE TABLE a (id INT);\nCREATE TABLE   (id INT, a INT REFERENCES a);\n",
    )]);
    assert_eq!(labels(&ext), set(&["a.sql", "a", "\"\"\"b\"()"]));
    assert_eq!(edges(&ext), set(&[]));
}

/// `Users` and `users` share a stub id, but each file binds the table it spells.
#[test]
fn test_each_file_binds_its_own_spelling() {
    let ext = run(&[
        ("a.sql", "CREATE TABLE Users (id int);"),
        ("b.sql", "CREATE TABLE users (id int);"),
        ("c.sql", "CREATE VIEW v AS SELECT * FROM Users;"),
        ("d.sql", "CREATE VIEW w AS SELECT * FROM users;"),
    ]);
    assert_eq!(
        edges(&ext),
        set(&["v -reads_from-> Users", "w -reads_from-> users"])
    );
}
