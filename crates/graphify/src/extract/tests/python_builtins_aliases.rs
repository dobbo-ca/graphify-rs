//! D-093 (B22) and D-094 (B23): the pyalias and d102/py1 fixtures of the parity work.

use crate::extract::file_from_bytes;

// A bare call of a builtin exception binds to nothing unless the file imports or defines it.
#[test]
fn test_py_builtin_exceptions_bind_only_when_imported() {
    crate::extract::kinds::register_kinds();
    let svc = file_from_bytes(
        "pkg/svc.py",
        b"class NotImplementedError(Exception):\n    pass\n",
    );
    assert!(svc.defs.iter().any(|d| d.name == "NotImplementedError"));
    let app = file_from_bytes(
        "pkg/app.py",
        concat!(
            "def boom():\n",
            "    raise NotImplementedError(\"x\")\n",
            "\n",
            "def other():\n",
            "    TimeoutError()\n"
        )
        .as_bytes(),
    );
    assert!(app.calls.is_empty(), "calls = {}", app.calls.len());
    let imp = file_from_bytes(
        "pkg/imp.py",
        concat!(
            "from pkg.svc import NotImplementedError\n",
            "\n",
            "def boom2():\n",
            "    raise NotImplementedError(\"y\")\n"
        )
        .as_bytes(),
    );
    assert_eq!(imp.calls.len(), 1);
}

// TypeAlias, `type X =` and NewType make type nodes; a re-export of the same name does not.
#[test]
fn test_py_type_alias_nodes() {
    crate::extract::kinds::register_kinds();
    let src = concat!(
        "from typing import TypeAlias, NewType\n",
        "UserId = NewType(\"UserId\", int)\n",
        "Payload: TypeAlias = dict[str, int]\n",
        "type Pair = tuple[int, int]\n",
        "Same: TypeAlias = other.Same\n",
        "type Twin = mod.Twin\n",
        "Kept = NewType(\"Kept\", Kept)\n",
        "x = 1\n"
    );
    let res = file_from_bytes("mytypes.py", src.as_bytes());
    let mut got: Vec<&str> = res.defs.iter().map(|d| d.name.as_str()).collect();
    got.sort();
    assert_eq!(got, ["Kept", "Pair", "Payload", "UserId"]);
}
