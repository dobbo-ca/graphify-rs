//! Upstream `test_solidity_extractor.py` and `test_solidity_inherited_calls.py`, on the whole
//! pipeline. Not ported: the changed-files rebuild (`sol_refs` is part of each cached result) and
//! the missing-parser hint.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &names, 1)
}

/// `source relation target`: a member reads `Owner.name`, and a target in another file than the
/// source also `@file`.
fn edges(x: &Extraction, relations: &[&str]) -> Vec<String> {
    let node = |id: &str| x.nodes.iter().find(|n| n.id == id);
    let name = |id: &str| {
        let label = node(id).map_or_else(|| format!("?{id}"), |n| n.label.to_string());
        let owner = x
            .edges
            .iter()
            .find(|e| e.target == id && (e.relation.as_str() == "method" || label == "Deposited"));
        match owner.and_then(|e| node(&e.source)) {
            Some(o) => format!("{}.{label}", o.label),
            None => label,
        }
    };
    let file = |id: &str| node(id).map_or(String::new(), |n| n.source_file.to_string());
    let mut out: Vec<String> = x
        .edges
        .iter()
        .filter(|e| relations.contains(&e.relation.as_str()))
        .map(|e| {
            let (from, to) = (file(&e.source), file(&e.target));
            let at = match to == from {
                true => String::new(),
                false => format!(" @{to}"),
            };
            format!(
                "{} {} {}{at}",
                name(&e.source),
                e.relation.as_str(),
                name(&e.target)
            )
        })
        .collect();
    out.sort();
    out
}

fn want(x: &Extraction, relations: &[&str], expected: &[&str]) {
    let mut expected: Vec<&str> = expected.to_vec();
    expected.sort();
    assert_eq!(edges(x, relations), expected);
}

const CONTEXT: &str = "abstract contract Context {
    function _msgSender() internal view virtual returns (address) { return msg.sender; }
}
";
const OWNABLE: &str = r#"import {Context} from "./Context.sol";
abstract contract Ownable is Context {
    address private _owner;
    modifier onlyOwner() { _checkOwner(); _; }
    function owner() public view returns (address) { return _owner; }
    function _checkOwner() internal view { require(owner() == _msgSender()); }
}
"#;

#[test]
fn solidity_inherited_calls_and_modifiers_bind_through_the_bases() {
    let vault = r#"import {Ownable} from "./Ownable.sol";
contract Vault is Ownable {
    function sweep() external onlyOwner { _msgSender(); }
    function lone() external { helper(); require(true); }
}
"#;
    let x = run(&[
        ("Context.sol", CONTEXT),
        ("Ownable.sol", OWNABLE),
        ("Vault.sol", vault),
        (
            "Other.sol",
            "contract Other { function helper() internal {} }\n",
        ),
    ]);
    want(
        &x,
        &["calls", "uses"],
        &[
            "Ownable.onlyOwner() calls Ownable._checkOwner()",
            "Ownable._checkOwner() calls Ownable.owner()",
            "Ownable._checkOwner() calls Context._msgSender() @Context.sol",
            "Vault.sweep() uses Ownable.onlyOwner() @Ownable.sol",
            "Vault.sweep() calls Context._msgSender() @Context.sol",
        ],
    );
}

#[test]
fn solidity_super_follows_the_c3_linearization() {
    let bases = "contract A { function g(uint x) internal virtual {} }
contract B is A { function g(uint x) internal virtual override { super.g(x); } }
contract P { function h() internal virtual {} }
contract Q { function h() internal virtual {} }
";
    let child = r#"import {A, B, P, Q} from "./Bases.sol";
contract C is B { function g(uint x) internal override { x > 0 || super.g(x); } }
contract D is P, Q { function run() external { h(); this.h(); } }
"#;
    let x = run(&[("Bases.sol", bases), ("C.sol", child)]);
    want(
        &x,
        &["calls"],
        &[
            "B.g() calls A.g()",
            "C.g() calls B.g() @Bases.sol",
            "D.run() calls Q.h() @Bases.sol",
        ],
    );
}

#[test]
fn solidity_members_imports_enums_and_using() {
    let counter = r#"import "../utils/Lib.sol";
function free(uint a) pure returns (uint) { return a; }
function twice(uint a) pure returns (uint) { return free(free(a)); }
contract Counter is Missing {
    using Lib for uint;
    using {free} for uint;
    struct Item { uint value; }
    enum State { On, Off }
    uint public count;
    modifier guarded() { _; }
    constructor() {}
    function run() public guarded { record(); this.record(1); }
    function record() internal {}
    function record(uint value) internal {}
}
"#;
    let x = run(&[
        ("src/a/Counter.sol", counter),
        (
            "src/utils/Lib.sol",
            "library Lib { function touch(uint v) internal {} }\n",
        ),
    ]);
    want(
        &x,
        &["imports_from", "inherits", "uses", "calls", "case_of"],
        &[
            "Counter.sol imports_from Lib.sol @src/utils/Lib.sol",
            "Counter inherits Missing @",
            "Counter uses Lib @src/utils/Lib.sol",
            "Counter uses free()",
            "Counter.run() uses Counter.guarded()",
            "Counter.run() calls Counter.record()",
            "Counter.run() calls Counter.record()",
            "State case_of On",
            "State case_of Off",
            "twice() calls free()",
        ],
    );
}

#[test]
fn solidity_emit_revert_and_qualified_errors() {
    let errors = "library Errors { error Low(uint256 have); }
interface IVault { event Deposited(uint256 amount); }
contract Base is IVault { error Zero(); }
";
    let vault = r#"import {Errors, Base} from "./Errors.sol";
contract Vault is Base {
    function deposit(uint v) external {
        if (v == 0) revert Zero();
        if (v == 1) revert Errors.Low(v);
        require(v > 2, Errors.Low(v));
        emit Deposited(v);
        revert Zero(1);
        revert Missing.Low(v);
    }
}
"#;
    let x = run(&[
        ("Errors.sol", errors),
        ("Other.sol", "library Errors { error Low(uint256 have); }\n"),
        ("Vault.sol", vault),
    ]);
    want(
        &x,
        &["calls"],
        &[
            "Vault.deposit() calls Zero @Errors.sol",
            "Vault.deposit() calls Low @Errors.sol",
            "Vault.deposit() calls IVault.Deposited @Errors.sol",
        ],
    );
}

#[test]
fn solidity_typed_receivers_and_using_for() {
    let token = "interface IERC20 { function transfer(address to, uint v) external; }
contract Token is IERC20 { function transfer(address to, uint v) external {} }
";
    let lib = "library Sets {
    struct Set { uint a; }
    function add(Set storage s, address v) internal {}
    function add(uint s, uint v) internal {}
}
type Price is uint128;
using {plus} for Price global;
function plus(Price a, Price b) pure returns (Price) { return a; }
";
    let vault = r#"import {IERC20 as T} from "./Token.sol";
import {Sets, Price} from "./Sets.sol";
contract Base { T internal hevm; function token() public view returns (T) { return hevm; } }
contract Vault is Base {
    using Sets for Sets.Set;
    Sets.Set private _set;
    mapping(bytes32 => Sets.Set) private _members;
    function pay(T t, address a) external { t.transfer(a, 1); }
    function cast(address a) external { T(a).transfer(a, 1); }
    function viaBase(address a) external { hevm.transfer(a, 1); }
    function viaResult(address a) external { token().transfer(a, 1); }
    function direct(address a) external { _set.add(a); }
    function element(address a) external { _members[0].add(a); }
    function total(Price a, Price b) external { a.plus(b); }
    function no(address a, uint x) external { x.add(a); unknown.transfer(a, 1); }
}
"#;
    let x = run(&[
        ("Token.sol", token),
        ("Sets.sol", lib),
        ("Vault.sol", vault),
    ]);
    want(
        &x,
        &["calls"],
        &[
            "Vault.pay() calls IERC20.transfer() @Token.sol",
            "Vault.cast() calls IERC20.transfer() @Token.sol",
            "Vault.viaBase() calls IERC20.transfer() @Token.sol",
            "Vault.viaResult() calls Base.token()",
            "Vault.viaResult() calls IERC20.transfer() @Token.sol",
            "Vault.direct() calls Sets.add() @Sets.sol",
            "Vault.element() calls Sets.add() @Sets.sol",
            "Vault.total() calls plus() @Sets.sol",
        ],
    );
}

#[test]
fn solidity_underscore_twins_and_salted_file_ids_keep_their_calls() {
    // `_grant`/`grant` share a plain id, and so do the files `a/b.sol` and `a_b.sol`.
    let roles = r#"import "../a_b.sol";
contract Roles is Under {
    function grant(uint r) public { _grant(r); u(); }
    function _grant(uint r) internal {}
}
"#;
    let x = run(&[
        ("a_b.sol", "contract Under { function u() internal {} }\n"),
        ("a/b.sol", roles),
    ]);
    want(
        &x,
        &["inherits", "calls"],
        &[
            "Roles inherits Under @a_b.sol",
            "Roles.grant() calls Roles._grant()",
            "Roles.grant() calls Under.u() @a_b.sol",
        ],
    );
}

#[test]
fn solidity_markdown_span_names_a_contract_or_a_function() {
    let vault = "contract Vault { event Moved(uint a); function deposit(uint a) public {} }
library Maths { function maxOf(uint a) internal {} }
";
    let readme = "# Doc\nSee `Vault`, `deposit()`, `maxOf`, `Maths` and `Moved`.\n";
    let x = run(&[("Vault.sol", vault), ("README.md", readme)]);
    let targets = edges(&x, &["references"]);
    let targets: Vec<&str> = targets
        .iter()
        .filter_map(|e| e.split_once("references "))
        .map(|e| e.1)
        .collect();
    assert_eq!(
        targets,
        [
            "Maths.maxOf() @Vault.sol",
            "Vault @Vault.sol",
            "Vault.deposit() @Vault.sol"
        ]
    );
}

#[test]
fn solidity_stub_of_a_case_twin_is_not_the_base() {
    // `A` and `a` have one placeholder id.
    let x = run(&[(
        "L.sol",
        "contract L is A { using {F.a} for uint; struct F { bytes a; } }\n",
    )]);
    want(&x, &["inherits", "uses"], &["L inherits A @", "L uses a"]);
}

#[test]
fn solidity_contract_declared_twice_has_the_using_of_the_first() {
    let x = run(&[(
        "C.sol",
        "library L { function at(uint a) internal {} }
contract C { }
contract C { using L for uint; function f(uint x) public { x.at(); } }
",
    )]);
    want(&x, &["calls"], &[]);
}

/// Each took minutes, or did not end.
#[test]
fn solidity_generated_code_takes_linear_time() {
    // Two ways down from each level, and a cycle at the end.
    let mut ladder =
        "contract A0 is B0 {} contract B0 is A0 { function f() public {} }\n".to_string();
    for i in 1..60 {
        let j = i - 1;
        ladder += &format!(
            "contract A{i} is A{j}, B{j} {{ function g() public {{ f(); }} }} contract B{i} is A{j}, B{j} {{}}\n"
        );
    }
    let chain = format!(
        "contract C {{ function f(I x) public {{ g(); x{}; }} function g() public {{}} }}
interface I {{ function f() external; }}\n",
        ".f()".repeat(100_000)
    );
    let mut deep = String::from("contract D0 { function f() public {} }\n");
    for i in 1..3000 {
        deep += &format!(
            "contract D{i} is D{} {{ function g() public {{ f(); }} }}\n",
            i - 1
        );
    }
    let wide: String = (0..20_000)
        .map(|i| format!("contract E{i} {{}}\n"))
        .collect();
    let bases: Vec<String> = (0..20_000).map(|i| format!("E{i}")).collect();
    let wide = format!(
        "{wide}contract W is {} {{ function g() public {{ f(); }} }}\n",
        bases.join(", ")
    );
    let x = run(&[
        ("Ladder.sol", &ladder),
        ("Chain.sol", &chain),
        ("Deep.sol", &deep),
        ("Wide.sol", &wide),
    ]);
    let calls = |file: &str| {
        let of = |e: &&crate::model::Edge| {
            e.relation.as_str() == "calls" && e.source_file.as_str() == file
        };
        x.edges.iter().filter(of).count()
    };
    assert_eq!(calls("Ladder.sol"), 59);
    assert_eq!(calls("Chain.sol"), 2);
    // A contract reads 256 types of its hierarchy.
    assert_eq!(calls("Deep.sol"), 255);
}
