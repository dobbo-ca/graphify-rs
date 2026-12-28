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

/// The `schema -contains-> object` edges as `(schema, object)` labels.
fn members(ext: &Extraction) -> BTreeSet<String> {
    let labels: HashMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "contains" && e.source.starts_with("sql:schema:"))
        .map(|e| {
            format!(
                "{}: {}",
                labels[e.source.as_str()],
                labels[e.target.as_str()]
            )
        })
        .collect()
}

/// `(id, label, source_file)` of the schema nodes.
fn schemas(ext: &Extraction) -> Vec<(&str, &str, &str)> {
    let mut out: Vec<_> = ext
        .nodes
        .iter()
        .filter(|n| n.id.starts_with("sql:schema:"))
        .map(|n| (n.id.as_str(), n.label.as_str(), n.source_file.as_str()))
        .collect();
    out.sort();
    out
}

/// D-972: one node per schema, that contains what is named in it.
#[test]
fn test_schema_contains_its_qualified_objects() {
    let ext = run(&[
        (
            "a.sql",
            "CREATE TABLE sales.users (id int);\n\
             CREATE TABLE hr.users (id int);\n\
             CREATE TABLE plain (id int REFERENCES shop.hr.staff(id));\n\
             CREATE VIEW \"Sales\".v AS SELECT * FROM [sales].[users], ops.missing;\n\
             CREATE FUNCTION sales.f() RETURNS int AS $$ SELECT 1 $$ LANGUAGE sql;\n\
             CREATE TRIGGER sales.tr AFTER INSERT ON sales.users FOR EACH ROW EXECUTE FUNCTION sales.f();\n",
        ),
        (
            "b.sql",
            "CREATE VIEW w AS SELECT * FROM SALES.users JOIN ops.missing ON 1 = 1;\n",
        ),
        (
            "c.sql",
            "CREATE SCHEMA IF NOT EXISTS sales AUTHORIZATION joe;\n",
        ),
    ]);
    assert_eq!(
        schemas(&ext),
        [
            ("sql:schema:hr", "hr", ""),
            ("sql:schema:ops", "ops", ""),
            ("sql:schema:sales", "sales", "c.sql"),
        ]
    );
    assert_eq!(
        members(&ext),
        set(&[
            "sales: sales.users",
            "hr: hr.users",
            "hr: shop.hr.staff",
            "sales: \"Sales\".v",
            "sales: sales.f()",
            "sales: sales.tr",
            "ops: ops.missing",
        ])
    );
    assert!(ext.edges.iter().any(|e| e.source == "c_sql"
        && e.target == "sql:schema:sales"
        && e.relation.as_str() == "contains"));
}

#[test]
fn test_create_schema_forms() {
    let ext = run(&[(
        "a.sql",
        "CREATE SCHEMA [Audit] AUTHORIZATION [dbo]\nGO\n\
         CREATE SCHEMA AUTHORIZATION joe;\n\
         CREATE OR REPLACE TRANSIENT SCHEMA db.raw;\n\
         -- CREATE SCHEMA ghost;\n\
         SELECT 'CREATE SCHEMA fake';\n\
         CREATE PROCEDURE p @x INT AS SELECT 1\n",
    )]);
    assert_eq!(
        schemas(&ext),
        [
            ("sql:schema:audit", "Audit", "a.sql"),
            ("sql:schema:joe", "joe", "a.sql"),
            ("sql:schema:raw", "raw", "a.sql"),
        ]
    );
}

#[test]
fn test_no_schema_without_a_qualified_name() {
    let ext = run(&[(
        "a.sql",
        "CREATE TABLE a (id int);\nCREATE VIEW v AS SELECT * FROM a, db..b;\n",
    )]);
    assert_eq!(schemas(&ext), []);
}

/// D-972: quoted names, and what looks like a schema and is none.
#[test]
fn test_schema_of_a_written_name() {
    let ext = run(&[(
        "a.sql",
        "CREATE SCHEMA `my-shop`;\n\
         CREATE TABLE `my-shop`.users (id int);\n\
         CREATE VIEW a AS SELECT * FROM \"x.y\".t JOIN \"p..q\".t ON 1 = 1 JOIN \"m@n\".t ON 1 = 1;\n\
         CREATE VIEW b AS SELECT * FROM srv.db.hr.t6;\n\
         CREATE VIEW c AS SELECT * FROM orders o, o.items i;\n\
         CREATE VIEW d AS SELECT * FROM ops.emp ops JOIN ops.dept d ON 1 = 1;\n\
         CREATE VIEW e AS SELECT * FROM `proj.data-set.tbl`;\n",
    )]);
    let made: Vec<_> = schemas(&ext).into_iter().map(|s| s.1).collect();
    assert_eq!(made, ["hr", "m@n", "my-shop", "ops", "p..q", "x.y"]);

    // The same in a file that the grammar cannot parse.
    let ext = run(&[(
        "a.sql",
        "CREATE PROCEDURE dbo.p AS\nBEGIN\n\
         SELECT * FROM [x.y].[t] JOIN srv.db.hr.t6 ON 1 = 1;\n\
         SELECT 1 FROM orders o, o.items;\nEND\nGO\n\
         CREATE TABLE tempdb.dbo.#t (id int);\n\
         CREATE FUNCTION f() RETURNS trigger AS $$ BEGIN\n\
         SELECT 1 INTO NEW.total FROM ops.a; END $$ LANGUAGE plpgsql;\nCREATE TABLE z (((;\n",
    )]);
    let made: Vec<_> = schemas(&ext).into_iter().map(|s| s.1).collect();
    assert_eq!(made, ["dbo", "hr", "ops", "x.y"]);
}

/// T-SQL runs `CREATE SCHEMA` from a string; a permission or a template names no schema.
#[test]
fn test_create_schema_in_exec_and_no_name() {
    let ext = run(&[(
        "a.sql",
        "IF SCHEMA_ID('a') IS NULL EXEC('CREATE SCHEMA [a] AUTHORIZATION dbo');\nGO\n\
         EXECUTE sys.sp_executesql N'CREATE SCHEMA b';\nGO\n\
         CREATE EXTERNAL SCHEMA IF NOT EXISTS c FROM DATA CATALOG;\n\
         -- EXEC('CREATE SCHEMA no1')\n\
         EXEC('CREATE SCHEMA no2_' + @x);\n\
         GRANT CREATE SCHEMA TO joe;\nGRANT CREATE SCHEMA ON DATABASE d TO ROLE r;\n\
         SHOW CREATE SCHEMA no3;\n\
         CREATE SCHEMA IF NOT EXISTS {{ target.schema }};\n\
         CREATE SCHEMA AUTHORIZATION :who;\n",
    )]);
    let made: Vec<_> = schemas(&ext).into_iter().map(|s| s.1).collect();
    assert_eq!(made, ["a", "b", "c"]);
}

/// A schema over many files changes no community, no path between its objects and no answer.
#[test]
fn test_schema_shapes_no_analysis() {
    let build = |schema: &str| {
        let mut files = vec![("init.sql".to_string(), format!("CREATE SCHEMA {schema}x;"))];
        for m in ["order", "staff", "stock", "audit"] {
            for i in 0..12 {
                let fks: String = [(i + 1) % 12, (i + 3) % 12, 0]
                    .iter()
                    .filter(|&&j| j != i)
                    .map(|j| format!(", c{j} int REFERENCES {schema}{m}{j}(id)"))
                    .collect();
                files.push((
                    format!("{m}{i}.sql"),
                    format!("CREATE TABLE {schema}{m}{i} (id int{fks});"),
                ));
            }
        }
        let files: Vec<_> = files
            .iter()
            .map(|(f, s)| (f.as_str(), s.as_str()))
            .collect();
        crate::graph::build(run(&files))
    };
    let g = build("dbo.");
    assert!(g.node_ids().iter().any(|id| *id == "sql:schema:dbo"));
    for exclude_hubs in [0, 90] {
        let knobs = crate::cluster::Knobs {
            exclude_hubs,
            ..Default::default()
        };
        let groups = crate::cluster::cluster_with(&g, knobs);
        for m in ["order", "staff", "stock", "audit"] {
            let of = |c: &&Vec<crate::model::Text>| c.iter().any(|id| id.starts_with(m));
            assert_eq!(groups.values().filter(of).count(), 1, "{m} {exclude_hubs}");
        }
        let names = crate::cluster::label_communities_by_hub(&g, &groups);
        assert!(!names.values().any(|n| n == "dbo"), "{names:?}");
    }
    let groups = crate::cluster::cluster(&g);
    let names = crate::cluster::label_communities_by_hub(&g, &groups);
    for q in crate::analyze::suggest_questions(&g, &groups, &names, 20) {
        assert_ne!(q.kind, "bridge_node", "{}", q.question);
    }
}

/// A stub that binds to a definition takes no schema of its own spelling.
#[test]
fn test_bound_stub_leaves_no_schema() {
    let ext = run(&[
        ("a.sql", "CREATE TABLE salesusers (id int);"),
        ("b.sql", "CREATE VIEW v AS SELECT * FROM sales.users;"),
    ]);
    assert_eq!(schemas(&ext), []);
    assert_eq!(edges(&ext), set(&["v -reads_from-> salesusers"]));
}

/// No other language binds to a schema, and analysis takes it for a file-like node.
#[test]
fn test_schema_captures_nothing() {
    let sql = "CREATE SCHEMA Sales;\nCREATE TABLE Sales.a (id int);\n\
               CREATE TABLE Sales.b (id int);\n\
               CREATE FUNCTION Sales.f() RETURNS int AS $$ SELECT 1 $$ LANGUAGE sql;\n";
    let py = "def run():\n    Sales()\n    f()\n\nclass C(Sales):\n    pass\n";
    let md = "# Doc\n\nSee `Sales` and `Sales()` and `f()`.\n";
    let java = "import x.Sales;\nclass D extends Sales {}\n";
    let files = [("m.py", py), ("d.md", md), ("D.java", java)];
    let alone = run(&files);
    let mut all = vec![("s.sql", sql)];
    all.extend(files);
    let ext = run(&all);
    let into_sql = |e: &&crate::model::Edge| {
        e.source_file.as_str() != "s.sql"
            && (e.target.starts_with("sql:schema:") || e.target.starts_with("s_"))
    };
    assert_eq!(ext.edges.iter().filter(into_sql).count(), 0);
    assert_eq!(
        edges(&alone),
        edges(&ext)
            .into_iter()
            .filter(|e| !e.starts_with("s.sql ") && !e.starts_with("Sales -contains-> "))
            .collect()
    );

    let g = crate::graph::build(ext);
    let gods = crate::analyze::god_nodes(&g, 10, 0);
    assert!(gods.iter().all(|n| n.id != "sql:schema:sales"), "{gods:?}");
    // Nothing calls `Sales.f()`, and its schema does not make it an entity.
    assert!(gods.iter().all(|n| n.id != "s_sql_sales_f"), "{gods:?}");
    assert!(
        crate::analyze::method_ids(&g)
            .iter()
            .all(|id| *id != "s_sql_sales_f")
    );
}

/// Error recovery as tree-sitter 0.25.10 (arborist-rs#83): 0.25.0 read this as one error and lost
/// the view.
#[test]
fn a_truncated_view_is_kept() {
    let ext = run(&[("v.sql", "CREATE VIEW v AS SELECT ")]);
    assert!(labels(&ext).contains("v"), "{:?}", labels(&ext));
}
