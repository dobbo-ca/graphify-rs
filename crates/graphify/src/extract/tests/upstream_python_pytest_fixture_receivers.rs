//! #345 (D-236): a pytest fixture types the parameter of the same name in the test or fixture that
//! takes it. Upstream 0.9.126 `tests/test_python_pytest_fixture_receivers.py` and the cases of
//! #345.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};
use crate::model::{Confidence, Relation};

const TESTING: (&str, &str) = (
    "app/testing.py",
    "class CliRunner:\n    def invoke(self, cli): return cli\n",
);
const OTHER: (&str, &str) = (
    "app/other.py",
    "class Other:\n    def invoke(self, cli): return cli\n",
);
const CONFTEST: (&str, &str) = (
    "tests/conftest.py",
    "import pytest
from app.testing import CliRunner

@pytest.fixture
def runner():
    return CliRunner()
",
);

const CLI: &str = "app_testing_py_clirunner_invoke";
const OTH: &str = "app_other_py_other_invoke";
const TEST: &str = "tests_test_cli_py_test_run";

const RUN: &str = "def test_run(runner):\n    runner.invoke(None)\n";

/// The `calls` edges of `base` overlaid with `over`, the same with 1 and 4 workers.
fn calls(base: &[(&str, &str)], over: &[(&str, &str)]) -> BTreeSet<String> {
    crate::extract::kinds::register_kinds();
    let mut srcs: Vec<(&str, &str)> = base.to_vec();
    for &(f, s) in over {
        srcs.retain(|x| x.0 != f);
        srcs.push((f, s));
    }
    srcs.sort_by_key(|x| x.0);
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let run = |workers| -> BTreeSet<String> {
        resolve(&results, &files, workers)
            .edges
            .iter()
            .filter(|e| e.relation == Relation::CALLS)
            .inspect(|e| {
                if e.source.ends_with("test_run") && e.target == CLI {
                    assert_eq!(e.confidence, Confidence::INFERRED);
                }
            })
            .map(|e| format!("{} {}", e.source, e.target))
            .collect()
    };
    let one = run(1);
    assert_eq!(one, run(4));
    one
}

/// The `invoke` targets of `source`.
fn invokes<'a>(got: &'a BTreeSet<String>, source: &str) -> Vec<&'a str> {
    got.iter()
        .filter_map(|e| e.strip_prefix(source)?.strip_prefix(' '))
        .filter(|t| t.ends_with("invoke"))
        .collect()
}

/// `tests/test_cli.py` with `test` beside the class files and the conftest, plus `over`.
fn check(name: &str, test: &str, over: &[(&str, &str)], want: &[&str]) {
    let mut o = vec![("tests/test_cli.py", test)];
    o.extend_from_slice(over);
    let got = calls(&[TESTING, OTHER, CONFTEST], &o);
    assert_eq!(invokes(&got, TEST), want, "{name}: {got:#?}");
}

/// The same with the conftest fixture body `fix` under `imports`.
fn fixture(name: &str, imports: &str, fix: &str, want: &[&str]) {
    let conftest = format!("import pytest\n{imports}\n\n@pytest.fixture\n{fix}\n");
    check(name, RUN, &[("tests/conftest.py", &conftest)], want);
}

const IMP: &str = "from app.testing import CliRunner";
const OIMP: &str = "from app.other import Other";

#[test]
fn test_conftest_fixture_types_the_test_parameter() {
    check("u01", RUN, &[], &[CLI]);
}

#[test]
fn test_return_annotations_and_bodies_type_a_fixture() {
    for (name, fix) in [
        (
            "iter",
            "def runner() -> Iterator[CliRunner]:\n    yield make()",
        ),
        (
            "split",
            "def runner() -> Generator[\n    CliRunner,\n    None,\n    None,\n]:\n    yield make()",
        ),
        (
            "spaced",
            "def runner() -> Iterator[ CliRunner ]:\n    yield make()",
        ),
        (
            "twice",
            "def runner() -> Iterator[Iterator[CliRunner]]:\n    yield make()",
        ),
        ("plain", "def runner() -> CliRunner:\n    return make()"),
        ("local", "def runner():\n    r = CliRunner()\n    yield r"),
        ("param", "def runner(r: CliRunner):\n    return r"),
        (
            "two",
            "def runner(x):\n    if x:\n        return CliRunner()\n    return CliRunner()",
        ),
        (
            "finally",
            "def runner():\n    try:\n        pass\n    finally:\n        return CliRunner()",
        ),
        (
            "outer",
            "def runner():\n    r = CliRunner()\n    def fin():\n        r = Other()\n    return r",
        ),
    ] {
        fixture(name, &format!("{IMP}\n{OIMP}"), fix, &[CLI]);
    }
    for (name, imports, fix) in [
        (
            "mod",
            "from app import testing",
            "def runner():\n    return testing.CliRunner()",
        ),
        (
            "mod ann",
            "from app import testing",
            "def runner() -> testing.CliRunner:\n    return make()",
        ),
        (
            "dotted",
            "import app.testing",
            "def runner():\n    return app.testing.CliRunner()",
        ),
        (
            "inside",
            "",
            "def runner():\n    from app.testing import CliRunner\n    return CliRunner()",
        ),
        (
            "star",
            "from app.testing import *",
            "def runner():\n    return CliRunner()",
        ),
        (
            "external first",
            "try:\n    from click.testing import CliRunner\nexcept ImportError:\n    from app.testing import CliRunner",
            "def runner():\n    return CliRunner()",
        ),
        (
            "namesake beside a module",
            "from click.testing import CliRunner\nfrom app import testing",
            "def runner():\n    return testing.CliRunner()",
        ),
        (
            "relative",
            "from .testing import CliRunner",
            "def runner():\n    return CliRunner()",
        ),
    ] {
        let over: &[_] = if name == "relative" {
            &[(
                "tests/testing.py",
                "class CliRunner:\n    def invoke(self): pass\n",
            )]
        } else {
            &[]
        };
        let conftest = format!("import pytest\n{imports}\n\n@pytest.fixture\n{fix}\n");
        let mut o = over.to_vec();
        o.push(("tests/conftest.py", &conftest));
        let want = if name == "relative" {
            "tests_testing_py_clirunner_invoke"
        } else {
            CLI
        };
        check(name, RUN, &o, &[want]);
    }
}

#[test]
fn test_an_unknown_or_external_type_binds_nothing() {
    for (name, imports, fix) in [
        (
            "two classes",
            IMP,
            "def runner(x):\n    if x:\n        return CliRunner()\n    return Other()",
        ),
        (
            "optional",
            IMP,
            "def runner() -> CliRunner | None:\n    return CliRunner()",
        ),
        (
            "quoted",
            IMP,
            "def runner() -> 'CliRunner':\n    return make()",
        ),
        (
            "list",
            IMP,
            "def runner() -> list[CliRunner]:\n    return make()",
        ),
        (
            "typing.",
            IMP,
            "def runner() -> typing.Iterator[CliRunner]:\n    yield make()",
        ),
        (
            "union",
            IMP,
            "def runner() -> Iterator[CliRunner] | None:\n    yield make()",
        ),
        ("attr", IMP, "def runner(r):\n    return r.app"),
        ("nothing", IMP, "def runner():\n    CliRunner()"),
        (
            "none",
            IMP,
            "def runner(x):\n    if x:\n        return None\n    return CliRunner()",
        ),
        (
            "yield from",
            IMP,
            "def runner():\n    yield from CliRunner()",
        ),
        (
            "external",
            "from click.testing import CliRunner\nfrom app.testing import h",
            "def runner():\n    return CliRunner()",
        ),
        (
            "external mod",
            "import click.testing\nfrom app import testing",
            "def runner():\n    return click.testing.CliRunner()",
        ),
        (
            "call qualifier",
            "from app import testing",
            "def runner():\n    return make().CliRunner()",
        ),
        (
            "param qualifier",
            "from app import testing",
            "def runner(sdk):\n    return sdk.CliRunner()",
        ),
        (
            "local class",
            IMP,
            "def runner():\n    class CliRunner:\n        pass\n    return CliRunner()",
        ),
        (
            "param reassigned",
            IMP,
            "def runner(r):\n    if r is None:\n        r = CliRunner()\n    return r",
        ),
        (
            "augmented",
            IMP,
            "def runner():\n    r = CliRunner()\n    r += 1\n    return r",
        ),
        (
            "inner def",
            IMP,
            "def runner(r):\n    def fin():\n        r = CliRunner()\n    return r",
        ),
    ] {
        fixture(name, imports, fix, &[]);
    }
    // An external class and a corpus class of its name in the fixture's own file.
    let conftest = "import pytest\nimport httpx\n\nclass Client:\n    def invoke(self): pass\n\n@pytest.fixture\ndef runner():\n    return httpx.Client()\n";
    check("namesake", RUN, &[("tests/conftest.py", conftest)], &[]);
}

#[test]
fn test_the_nearest_fixture_wins() {
    let own = "import pytest\nfrom app.other import Other\n\n@pytest.fixture\ndef runner():\n    return Other()\n\ndef test_run(runner):\n    runner.invoke(None)\n";
    check("u02 module", own, &[], &[OTH]);
    let untyped = "import pytest\n\n@pytest.fixture\ndef runner(make):\n    return make()\n\ndef test_run(runner):\n    runner.invoke(None)\n";
    check("u03 untyped", untyped, &[], &[]);
    let named = "import pytest\nfrom app.other import Other\n\n@pytest.fixture(name='runner')\ndef _runner():\n    return Other()\n\ndef test_run(runner):\n    runner.invoke(None)\n";
    check("name=", named, &[], &[OTH]);
    // An imported fixture is not followed, and hides the farther one.
    let imported = format!("from fixtures import runner\n{RUN}");
    check("imported", &imported, &[], &[]);
    let star = format!("from app.fix import *\n{RUN}");
    let fix = (
        "app/fix.py",
        "import pytest\n\n@pytest.fixture\ndef runner():\n    return make()\n",
    );
    check("star imported", &star, &[fix], &[]);

    let got = calls(
        &[TESTING, OTHER, CONFTEST],
        &[
            (
                "tests/unit/conftest.py",
                "import pytest\nfrom app.other import Other\n\n@pytest.fixture\ndef runner():\n    return Other()\n",
            ),
            ("tests/unit/test_a.py", RUN),
            ("tests/deep/er/test_b.py", RUN),
            (
                "other/conftest.py",
                "import pytest\nfrom app.testing import CliRunner\n\n@pytest.fixture\ndef runner2():\n    return CliRunner()\n",
            ),
            (
                "elsewhere/test_c.py",
                "def test_run(runner2):\n    runner2.invoke(None)\n",
            ),
        ],
    );
    assert_eq!(invokes(&got, "tests_unit_test_a_py_test_run"), [OTH]);
    assert_eq!(invokes(&got, "tests_deep_er_test_b_py_test_run"), [CLI]);
    assert!(invokes(&got, "elsewhere_test_c_py_test_run").is_empty());
}

#[test]
fn test_only_an_untouched_parameter_of_a_test_or_fixture_is_typed() {
    for (name, body) in [
        (
            "rebound",
            "def test_run(runner, other):\n    runner = other\n    runner.invoke(None)\n",
        ),
        (
            "for",
            "def test_run(runner):\n    for runner in []:\n        pass\n    runner.invoke(None)\n",
        ),
        (
            "with",
            "def test_run(runner):\n    with x() as runner:\n        runner.invoke(None)\n",
        ),
        (
            "del",
            "def test_run(runner):\n    del runner\n    runner.invoke(None)\n",
        ),
        (
            "nonlocal",
            "def test_run(runner):\n    def f():\n        nonlocal runner\n        runner = 1\n    runner.invoke(None)\n",
        ),
        (
            "import",
            "def test_run(runner):\n    from app import runner\n    runner.invoke(None)\n",
        ),
        (
            "comprehension",
            "def test_run(runner):\n    [runner.invoke(None) for runner in []]\n",
        ),
        (
            "lambda",
            "def test_run(runner):\n    f = lambda runner: runner.invoke(None)\n",
        ),
        (
            "nested def",
            "def test_run(runner):\n    def f():\n        runner.invoke(None)\n",
        ),
        (
            "default",
            "def test_run(runner=None):\n    runner.invoke(None)\n",
        ),
        ("star", "def test_run(*runner):\n    runner.invoke(None)\n"),
        ("helper", "def helper(runner):\n    runner.invoke(None)\n"),
        (
            "parametrize",
            "@pytest.mark.parametrize('runner', [1])\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
        (
            "argnames",
            "@pytest.mark.parametrize(argnames=['a', 'runner'], argvalues=[])\ndef test_run(a, runner):\n    runner.invoke(None)\n",
        ),
        (
            "names unread",
            "@pytest.mark.parametrize(NAMES, [])\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
        (
            "indirect other",
            "@pytest.mark.parametrize('runner, db', [], indirect=['db'])\ndef test_run(runner, db):\n    runner.invoke(None)\n",
        ),
        (
            "indirect false",
            "@pytest.mark.parametrize('runner', [], indirect=False)\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
        (
            "pytestmark",
            "pytestmark = [pytest.mark.parametrize('runner', [])]\n\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
        (
            "patch",
            "@mock.patch('app.other.Other')\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
    ] {
        check(name, body, &[], &[]);
    }
    for (name, body) in [
        (
            "attribute store",
            "def test_run(runner):\n    runner.timeout = 5\n    runner.invoke(None)\n",
        ),
        (
            "property read",
            "def test_run(runner):\n    runner.timeout\n    runner.invoke(None)\n",
        ),
        (
            "lambda body",
            "def test_run(runner):\n    f = lambda: runner.invoke(None)\n",
        ),
        (
            "inner binding",
            "def test_run(runner):\n    def f():\n        runner = 1\n    runner.invoke(None)\n",
        ),
        (
            "keyword only",
            "def test_run(*, runner):\n    runner.invoke(None)\n",
        ),
        (
            "indirect",
            "@pytest.mark.parametrize('runner', [1], indirect=True)\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
        (
            "indirect listed",
            "@pytest.mark.parametrize('runner', [1], indirect=['runner'])\ndef test_run(runner):\n    runner.invoke(None)\n",
        ),
        (
            "other parametrized",
            "@pytest.mark.parametrize('n', [1])\ndef test_run(n, runner):\n    runner.invoke(None)\n",
        ),
        (
            "patched before",
            "@patch('app.other.Other')\ndef test_run(other, runner):\n    runner.invoke(None)\n",
        ),
    ] {
        check(name, body, &[], &[CLI]);
    }
}

#[test]
fn test_class_fixtures_are_seen_by_the_class_and_its_subclasses() {
    let file = "tests/test_cli.py";
    let got = |src: &str| calls(&[TESTING, OTHER, CONFTEST], &[(file, src)]);
    let head = "import pytest\nfrom app.other import Other\n\nclass Base:\n    @pytest.fixture\n    def runner(self):\n        return Other()\n\n";
    let g = got(&format!(
        "{head}    def test_a(self, runner):\n        runner.invoke(None)\n\nclass TestB(Base):\n    def test_b(self, runner):\n        runner.invoke(None)\n\nclass TestC:\n    def test_c(self, runner):\n        runner.invoke(None)\n\ndef test_m(runner):\n    runner.invoke(None)\n"
    ));
    assert_eq!(invokes(&g, "tests_test_cli_py_base_test_a"), [OTH]);
    assert_eq!(invokes(&g, "tests_test_cli_py_testb_test_b"), [OTH]);
    assert_eq!(invokes(&g, "tests_test_cli_py_testc_test_c"), [CLI]);
    assert_eq!(invokes(&g, "tests_test_cli_py_test_m"), [CLI]);
    // An override that takes the fixture it overrides gets the base's, not the conftest's.
    let g = got(&format!(
        "{head}class TestB(Base):\n    @pytest.fixture\n    def runner(self, runner):\n        runner.invoke(None)\n        return runner\n"
    ));
    assert_eq!(invokes(&g, "tests_test_cli_py_testb_runner"), [OTH]);
    // A fixture under a class-body block, and a renamed one.
    let g = got(
        "import pytest\nfrom app.other import Other\n\nclass TestA:\n    if True:\n        @pytest.fixture(name='runner')\n        def _r(self):\n            return Other()\n\n    def test_a(self, runner):\n        runner.invoke(None)\n",
    );
    assert_eq!(invokes(&g, "tests_test_cli_py_testa_test_a"), [OTH]);
    // A class fixture of a conftest is not visible to a module.
    let g = calls(
        &[TESTING, OTHER],
        &[
            (
                "tests/conftest.py",
                "import pytest\nfrom app.other import Other\n\nclass X:\n    @pytest.fixture\n    def runner(self):\n        return Other()\n",
            ),
            (file, RUN),
        ],
    );
    assert!(invokes(&g, TEST).is_empty(), "{g:#?}");
}

#[test]
fn test_a_fixture_that_takes_its_own_name_gets_the_farther_one() {
    let src = "import pytest\nfrom app.other import Other\n\n@pytest.fixture\ndef runner(runner):\n    runner.invoke(None)\n    return Other()\n";
    let got = calls(&[TESTING, OTHER, CONFTEST], &[("tests/test_cli.py", src)]);
    assert_eq!(invokes(&got, "tests_test_cli_py_runner"), [CLI]);
}

#[test]
fn test_the_gate_and_the_decorators() {
    let got = calls(
        &[TESTING, OTHER, CONFTEST],
        &[("tests/cli_test.py", RUN), ("tests/checks.py", RUN)],
    );
    assert_eq!(invokes(&got, "tests_cli_test_py_test_run"), [CLI]);
    assert!(invokes(&got, "tests_checks_py_test_run").is_empty());
    for (deco, want) in [
        ("fixture", &[CLI][..]),
        ("fixture()", &[CLI]),
        ("pytest.fixture(scope='module')", &[CLI]),
        ("pytest_asyncio.fixture", &[CLI]),
        ("pt.fixture", &[]),
    ] {
        let conftest = format!("{IMP}\n\n@{deco}\ndef runner():\n    return CliRunner()\n");
        check(
            deco,
            RUN,
            &[("conftest.py", &conftest), ("tests/conftest.py", "")],
            want,
        );
    }
}

#[test]
fn test_the_fixture_replaces_the_name_guess_only_when_it_finds_a_method() {
    let guess = ("app/runner.py", "def invoke(x): return x\n");
    check("a48", RUN, &[guess], &[CLI]);
    // An unknown type keeps what the receiver's name bound before.
    let conftest = "import pytest\n\n@pytest.fixture\ndef runner():\n    return make()\n";
    check(
        "unknown",
        RUN,
        &[guess, ("tests/conftest.py", conftest)],
        &["app_runner_py_invoke"],
    );
}

#[test]
fn test_inherited_and_nested_class_methods() {
    let sub = (
        "app/sub.py",
        "from app.testing import CliRunner\n\nclass Sub(CliRunner):\n    pass\n\nclass Outer:\n    class Inner:\n        def invoke(self): pass\n",
    );
    for (ret, want) in [
        ("Sub()", CLI),
        ("Outer.Inner()", "app_sub_py_outer_inner_invoke"),
    ] {
        let conftest = format!(
            "import pytest\nfrom app.sub import Outer, Sub\n\n@pytest.fixture\ndef runner():\n    return {ret}\n"
        );
        check(ret, RUN, &[sub, ("tests/conftest.py", &conftest)], &[want]);
    }
}

#[test]
fn test_a_nearer_binding_that_is_no_known_fixture_hides_the_farther_one() {
    for bind in [
        "@pytest.yield_fixture\ndef runner():\n    yield Other()",
        "import pytest as pt\n\n@pt.fixture\ndef runner():\n    return Other()",
        "from pytest import fixture as fx\n\n@fx\ndef runner():\n    return Other()",
        "@async_fixture\nasync def runner():\n    return Other()",
        "runner = pytest.fixture(make)",
        "runner = mk(Other)",
        "if True:\n    runner: object = lambda_fixture('x')",
    ] {
        let test = format!("import pytest\nfrom app.other import Other\n\n{bind}\n\n{RUN}");
        check(bind, &test, &[], &[]);
    }
    for bind in [
        "    runner = pytest.fixture(make)\n",
        "    @pytest.yield_fixture\n    def runner(self):\n        yield 1\n",
    ] {
        let test = format!(
            "import pytest\n\nclass TestA:\n{bind}\n    def test_run(self, runner):\n        runner.invoke(None)\n"
        );
        let got = calls(&[TESTING, OTHER, CONFTEST], &[("tests/test_cli.py", &test)]);
        let found = invokes(&got, "tests_test_cli_py_testa_test_run");
        assert!(found.is_empty(), "{bind}: {got:#?}");
    }
    // A plain def and a call inside a function bind no fixture.
    let test = format!("def runner():\n    pass\n\ndef make():\n    runner = mk()\n\n{RUN}");
    check("plain def", &test, &[], &[CLI]);
}

#[test]
fn test_a_parametrize_mark_held_in_a_variable_is_read() {
    let mark = "runners = pytest.mark.parametrize('runner', [1])\n";
    for body in [
        "@runners\ndef test_run(runner):\n    runner.invoke(None)\n",
        "pytestmark = [runners]\n\ndef test_run(runner):\n    runner.invoke(None)\n",
    ] {
        check(body, &format!("import pytest\n{mark}\n{body}"), &[], &[]);
    }
    let in_class = format!(
        "import pytest\n\nclass TestA:\n    {mark}\n    @runners\n    def test_run(self, runner):\n        runner.invoke(None)\n"
    );
    let got = calls(
        &[TESTING, OTHER, CONFTEST],
        &[("tests/test_cli.py", &in_class)],
    );
    let found = invokes(&got, "tests_test_cli_py_testa_test_run");
    assert!(found.is_empty(), "{got:#?}");
    // A held mark that the test does not take.
    check(
        "not taken",
        &format!("import pytest\n{mark}\n{RUN}"),
        &[],
        &[CLI],
    );
}

#[test]
fn test_class_bases_that_may_come_first_in_resolution_order_give_no_edge() {
    let of = |name: &str, base: &str, class: &str| {
        format!(
            "class {name}{base}:\n    @pytest.fixture\n    def runner(self):\n        return {class}()\n\n"
        )
    };
    let head = "import pytest\nfrom app.other import Other\nfrom app.testing import CliRunner\n\n";
    let test = "    def test_run(self, runner):\n        runner.invoke(None)\n";
    let got = |classes: String| {
        let src = format!("{head}{classes}class TestT(A, B):\n{test}");
        let got = calls(&[TESTING, OTHER], &[("tests/test_cli.py", &src)]);
        invokes(&got, "tests_test_cli_py_testt_test_run")
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    // Python takes C's: TestT, A, C, B.
    let mro = of("C", "", "CliRunner") + "class A(C):\n    pass\n\n" + &of("B", "", "Other");
    assert!(got(mro).is_empty());
    // A override of its own base is first whatever the order.
    let linear = of("B", "", "Other") + &of("A", "(B)", "CliRunner");
    assert_eq!(got(linear), [CLI]);
}

#[test]
fn test_an_imported_fixture_hides_under_its_name_and_a_reassigned_class_is_untyped() {
    let fix = (
        "app/fx.py",
        "import pytest\n\n@pytest.fixture(name='runner')\ndef r2():\n    return make()\n",
    );
    let test = format!("from app.fx import r2\n{RUN}");
    check("imported name=", &test, &[fix], &[]);
    let test = format!("from app.fx import other\n{RUN}");
    check("another name", &test, &[fix], &[CLI]);
    fixture(
        "reassigned",
        &format!("{IMP}\nCliRunner = object"),
        "def runner():\n    return CliRunner()",
        &[],
    );
    fixture(
        "reassigned, annotated",
        &format!("{IMP}\nif True:\n    CliRunner = object"),
        "def runner() -> CliRunner:\n    pass",
        &[],
    );
}
