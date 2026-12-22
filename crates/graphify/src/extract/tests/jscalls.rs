//! graphify-go `internal/extract/jscalls_test.go`.

use crate::extract::file_from_bytes;

// One walk over the file must attribute each call to the body it sits in, in
// source order, and ignore calls outside every registered body.
#[test]
fn test_js_calls_one_walk() {
    crate::extract::kinds::register_kinds();
    let src = r#"import x from "./x";
top();
function a() { one(); x.two(() => three()); const m = require("m"); }
const b = () => four(), c = function () { five.six(); };
export class K {
  m() { this.seven(); }
  n() {}
  o() { eight(); }
}
between();
exports.p = () => { nine(); };
export default function d() { ten(); }
after.all();
"#;
    let res = file_from_bytes("src/f.ts", src.as_bytes());
    let got: Vec<(String, String, String, String)> = res
        .calls
        .iter()
        .map(|n| {
            let c = res.call(n);
            (c.caller_id, c.callee, c.recv, c.loc.to_string())
        })
        .collect();
    let want = [
        ("src_f_ts_a", "one", "", "L3"),
        ("src_f_ts_a", "two", "x", "L3"),
        ("src_f_ts_a", "three", "", "L3"),
        ("src_f_ts_a", "require", "", "L3"),
        ("src_f_ts_b", "four", "", "L4"),
        ("src_f_ts_c", "six", "five", "L4"),
        ("src_f_ts_k_m", "seven", "this", "L6"),
        ("src_f_ts_k_o", "eight", "", "L8"),
        ("src_f_ts_p", "nine", "", "L11"),
        ("src_f_ts_d", "ten", "", "L12"),
    ];
    assert_eq!(got.len(), want.len(), "calls = {got:?}\nwant {want:?}");
    for (i, w) in want.iter().enumerate() {
        let g = &got[i];
        assert_eq!(
            (g.0.as_str(), g.1.as_str(), g.2.as_str(), g.3.as_str()),
            *w,
            "call {i}"
        );
    }
    assert!(
        res.imps.len() == 2 && res.imps[1].spec == "m",
        "imports = {:?}, want ./x then m",
        res.imps
    );
}

/// #367 (D-224): a bare call to an upstream builtin global (`parseInt`, `print`) binds to another
/// file's definition only through an import; a same-file definition still binds (it shadows the
/// builtin, upstream drops that edge too and is not copied).
#[test]
fn bare_builtin_global_binds_cross_file_only_through_an_import() {
    crate::extract::kinds::register_kinds();
    let edges = crate::extract::tests::util::extract_all(&[
        (
            "a.js",
            "function print(){}\nfunction parseInt(){}\nfunction f(){ print(); parseInt('1'); helper(); }\n",
        ),
        (
            "b.js",
            "function helper(){}\nfunction g(){ parseInt('2'); print(); }\n",
        ),
        (
            "c.js",
            "import {parseInt} from './a.js';\nfunction h(){ parseInt('3'); }\n",
        ),
    ]);
    let mut calls: Vec<String> = edges
        .iter()
        .filter(|(_, r, _)| r == "calls")
        .map(|(s, _, t)| format!("{s} -> {t}"))
        .collect();
    calls.sort();
    assert_eq!(
        calls,
        [
            "f() -> helper()",
            "f() -> parseInt()",
            "f() -> print()",
            "h() -> parseInt()",
        ],
        "{edges:?}"
    );
}

/// #327 (D-229): a JSX element whose tag is a capitalised identifier calls that component
/// (upstream `extract.py` call types include `jsx_*`); an intrinsic tag (`<div>`) and a member
/// tag (`<Nav.Item>`) call nothing.
#[test]
fn jsx_component_usage_is_a_call() {
    crate::extract::kinds::register_kinds();
    let edges = crate::extract::tests::util::extract_all(&[
        (
            "page.tsx",
            "import { MyButton } from './button';\nimport * as Nav from './nav';\nfunction Local() { return <span/>; }\nexport function Page() {\n  return <div><MyButton label=\"x\"/><Nav.Item/><Local></Local><svg/></div>;\n}\n",
        ),
        (
            "button.tsx",
            "export function MyButton(p: any) { return <button/>; }\n",
        ),
        ("nav.tsx", "export function Item() { return <li/>; }\n"),
    ]);
    let mut calls: Vec<String> = edges
        .iter()
        .filter(|(_, r, _)| r == "calls")
        .map(|(s, _, t)| format!("{s} -> {t}"))
        .collect();
    calls.sort();
    assert_eq!(
        calls,
        ["Page() -> Local()", "Page() -> MyButton()"],
        "{edges:?}"
    );
}
