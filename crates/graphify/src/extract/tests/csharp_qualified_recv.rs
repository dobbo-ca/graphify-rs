//! D-142 (graphify-rs-0gc.93): C# calls through a static member of a type (`Audio.Instance.Click()`),
//! a namespace-qualified type (`Audio.Mixer.Reset()`) and a local initialised from one. Upstream
//! 0.9.126 `test_csharp_static_property_receiver.py` and `test_csharp_qualified_receiver_calls.py`;
//! Go has no node for a nested type, so the `Mixer.Bus.Mute()` cases are left out.

use super::csharp_calls_tests::cs_call_edges;

const RUN: &str = "Caller.Run()[Caller.cs]";

fn mixer(ns: &str) -> String {
    format!(
        "namespace {ns}\n{{\n    public class Mixer\n    {{\n        public static Mixer Instance {{ get; private set; }}\n        public bool Play() {{ return true; }}\n        public static void Reset() {{ }}\n    }}\n}}\n"
    )
}

fn caller(body: &str, ns: &str, head: &str, members: &str, base: &str) -> String {
    format!(
        "{head}namespace {ns}\n{{\n    public class Caller{base}\n    {{\n        {members}\n        public void Run() {{ {body} }}\n    }}\n}}\n"
    )
}

/// The targets of `Caller.Run()` as "target conf".
fn run_targets(files: &[(&str, &str)]) -> Vec<String> {
    cs_call_edges(files)
        .iter()
        .filter_map(|e| e.strip_prefix(&format!("{RUN} -> ")))
        .filter(|t| !t.starts_with("Caller.Make()"))
        .map(str::to_string)
        .collect()
}

fn net(body: &str) -> String {
    caller(body, "Acme.Systems.Net", "", "", "")
}

#[test]
fn test_qualified_static_member_receiver_resolves() {
    let audio = mixer("Acme.Systems.Audio");
    let legacy = mixer("Acme.Legacy");
    for body in [
        "var m = Audio.Mixer.Instance; m.Play();",
        "var m = Audio.Mixer.Instance; m?.Play();",
        "var m = Acme.Systems.Audio.Mixer.Instance; m.Play();",
        "Acme.Systems.Audio.Mixer.Instance.Play();",
        "Acme.Systems.Audio.Mixer.Instance?.Play();",
        "Audio.Mixer.Instance.Play();",
    ] {
        let c = net(body);
        let got = run_targets(&[
            ("Audio.cs", &audio),
            ("Legacy.cs", &legacy),
            ("Caller.cs", &c),
        ]);
        assert_eq!(got, ["Mixer.Play()[Audio.cs] INFERRED 0.85"], "{body}");
    }
}

#[test]
fn test_qualified_type_static_call_resolves() {
    let audio = mixer("Acme.Systems.Audio");
    let legacy = mixer("Acme.Legacy");
    for body in ["Acme.Systems.Audio.Mixer.Reset();", "Audio.Mixer.Reset();"] {
        let c = net(body);
        let got = run_targets(&[
            ("Audio.cs", &audio),
            ("Legacy.cs", &legacy),
            ("Caller.cs", &c),
        ]);
        assert_eq!(got, ["Mixer.Reset()[Audio.cs] EXTRACTED 1"], "{body}");
    }
}

#[test]
fn test_alias_and_same_short_name_bind_the_namespace_written() {
    let audio = mixer("Acme.Systems.Audio");
    let legacy = mixer("Acme.Legacy");
    let c = caller(
        "Snd.Mixer.Reset(); Snd.Mixer.Instance.Play();",
        "Acme.Systems.Net",
        "using Snd = Acme.Systems.Audio;\n",
        "",
        "",
    );
    let got = run_targets(&[
        ("Audio.cs", &audio),
        ("Legacy.cs", &legacy),
        ("Caller.cs", &c),
    ]);
    assert_eq!(
        got,
        [
            "Mixer.Play()[Audio.cs] INFERRED 0.85",
            "Mixer.Reset()[Audio.cs] EXTRACTED 1"
        ]
    );
    let c = net("Acme.Legacy.Mixer.Reset(); Legacy.Mixer.Instance.Play();");
    let got = run_targets(&[
        ("Audio.cs", &audio),
        ("Legacy.cs", &legacy),
        ("Caller.cs", &c),
    ]);
    assert_eq!(
        got,
        [
            "Mixer.Play()[Legacy.cs] INFERRED 0.85",
            "Mixer.Reset()[Legacy.cs] EXTRACTED 1"
        ]
    );
}

#[test]
fn test_innermost_enclosing_namespace_wins() {
    // `Audio` is Acme.Systems.Audio from Acme.Systems.Net, not the global namespace Audio.
    let (audio, global) = (mixer("Acme.Systems.Audio"), mixer("Audio"));
    let c = net("Audio.Mixer.Reset();");
    let got = run_targets(&[
        ("Audio.cs", &audio),
        ("Global.cs", &global),
        ("Caller.cs", &c),
    ]);
    assert_eq!(got, ["Mixer.Reset()[Audio.cs] EXTRACTED 1"]);
    // The inner namespace has no Mixer: no outward fallback.
    let holder = "namespace Acme.Systems.Audio\n{\n    public class Other { }\n}\n";
    let c = net("Audio.Mixer.Reset(); Audio.Mixer.Instance.Play();");
    let got = run_targets(&[
        ("Holder.cs", holder),
        ("Global.cs", &global),
        ("Caller.cs", &c),
    ]);
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn test_unknown_or_partial_names_give_no_edge() {
    let audio = mixer("Acme.Systems.Audio");
    let c = net(
        "Acme.Missing.Mixer.Reset(); Missing.Mixer.Instance.Play(); Acme.Systems.Audio.Missing.Reset(); Acme.Systems.Audio.Mixer.Missing.Play(); var m = Acme.Systems.Audio.Mixer.Missing; m.Play();",
    );
    assert!(run_targets(&[("Audio.cs", &audio), ("Caller.cs", &c)]).is_empty());
    // From Other.Place, `Audio` names nothing: no suffix guessing.
    let c = caller("Audio.Mixer.Reset();", "Other.Place", "", "", "");
    let got = cs_call_edges(&[("Audio.cs", &audio), ("Caller.cs", &c)]);
    assert!(!got.iter().any(|e| e.starts_with(RUN)), "{got:?}");
}

#[test]
fn test_head_both_type_and_namespace_gives_no_edge() {
    let audio = mixer("Acme.Systems.Audio");
    let clash = "namespace Acme.Systems.Net\n{\n    public class Audio { public class Mixer { public static void Reset() { } } }\n}\n";
    let c = net("Audio.Mixer.Reset(); Audio.Mixer.Instance.Play();");
    assert!(
        run_targets(&[("Audio.cs", &audio), ("Clash.cs", clash), ("Caller.cs", &c)]).is_empty()
    );
}

#[test]
fn test_nested_type_named_like_the_head_gives_no_edge() {
    let audio = mixer("Acme.Systems.Audio");
    let c = caller(
        "Audio.Mixer.Reset(); Audio.Mixer.Instance.Play();",
        "Acme.Systems.Net",
        "",
        "public class Audio { public class Mixer { } }",
        "",
    );
    assert!(run_targets(&[("Audio.cs", &audio), ("Caller.cs", &c)]).is_empty());
    // Declared on a base class in another file.
    let host = "namespace Acme.Systems.Net\n{\n    public class Host\n    {\n        protected class Audio { public class Mixer { } }\n    }\n}\n";
    let c = caller(
        "Audio.Mixer.Reset();",
        "Acme.Systems.Net",
        "",
        "",
        " : Host",
    );
    assert!(run_targets(&[("Audio.cs", &audio), ("Host.cs", host), ("Caller.cs", &c)]).is_empty());
}

#[test]
fn test_value_named_like_the_head_shadows_the_namespace() {
    let audio = mixer("Acme.Systems.Audio");
    let widget = "namespace Acme.Systems.Net\n{\n    public class Widget { }\n}\n";
    for (members, body) in [
        ("private Widget Audio;", "Audio.Mixer.Instance.Play();"),
        (
            "public Widget Audio { get; set; }",
            "Audio.Mixer.Instance.Play();",
        ),
        (
            "private Widget Audio;",
            "var m = Audio.Mixer.Instance; m.Play();",
        ),
        ("private Widget Audio;", "Audio.Mixer.Reset();"),
        ("private Widget Acme;", "Acme.Systems.Audio.Mixer.Reset();"),
        ("", "var Audio = Make(); Audio.Mixer.Instance.Play();"),
        (
            "",
            "var Acme = Make(); var m = Acme.Systems.Audio.Mixer.Instance; m.Play();",
        ),
    ] {
        let members = format!("{members} object Make() {{ return null; }}");
        let c = caller(body, "Acme.Systems.Net", "", &members, "");
        let got = run_targets(&[
            ("Audio.cs", &audio),
            ("Widget.cs", widget),
            ("Caller.cs", &c),
        ]);
        assert!(got.is_empty(), "{members} {body}: {got:?}");
    }
    let c = "namespace Acme.Systems.Net\n{\n    public class Caller\n    {\n        public void Run(object Audio) { Audio.Mixer.Instance.Play(); Audio.Mixer.Reset(); }\n    }\n}\n";
    assert!(run_targets(&[("Audio.cs", &audio), ("Caller.cs", c)]).is_empty());
    // A field of a base class declared in another file.
    let base = "namespace Acme.Systems.Net\n{\n    public class Widget { }\n    public class CallerBase { protected Widget Audio; }\n}\n";
    let c = caller(
        "Audio.Mixer.Instance.Play(); Audio.Mixer.Reset();",
        "Acme.Systems.Net",
        "",
        "",
        " : CallerBase",
    );
    assert!(run_targets(&[("Audio.cs", &audio), ("Base.cs", base), ("Caller.cs", &c)]).is_empty());
}

#[test]
fn test_static_property_receiver_uses_the_declared_type() {
    let audio = "public class Audio\n{\n    public static Other Instance { get; private set; }\n    public void Click() { }\n}\n";
    let other = "public class Other\n{\n    public void Click() { }\n}\n";
    let c = "public class Caller\n{\n    public void Run() { Audio.Instance.Click(); }\n}\n";
    let got = run_targets(&[("Audio.cs", audio), ("Other.cs", other), ("Caller.cs", c)]);
    assert_eq!(got, ["Other.Click()[Other.cs] INFERRED 0.85"]);
}

#[test]
fn test_short_name_under_using_resolves() {
    let (audio, legacy) = (mixer("Acme.Systems.Audio"), mixer("Acme.Legacy"));
    let c = caller(
        "Mixer.Instance.Play(); Mixer.Reset();",
        "Acme.Systems.Net",
        "using Acme.Systems.Audio;\n",
        "",
        "",
    );
    let got = run_targets(&[
        ("Audio.cs", &audio),
        ("Legacy.cs", &legacy),
        ("Caller.cs", &c),
    ]);
    assert_eq!(
        got,
        [
            "Mixer.Play()[Audio.cs] INFERRED 0.85",
            "Mixer.Reset()[Audio.cs] EXTRACTED 1"
        ]
    );
}

#[test]
fn test_new_is_not_suppressed_by_a_references_edge() {
    // `Make` names Ticket in its signature (a references edge) and builds one.
    let a = "namespace Demo\n{\n    public class Service\n    {\n        public Ticket Make() { return new Ticket(1); }\n    }\n}\n";
    let b = "namespace Demo\n{\n    public class Ticket\n    {\n        public Ticket(int id) { }\n    }\n}\n";
    let got = cs_call_edges(&[("A.cs", a), ("B.cs", b)]);
    assert!(
        got.iter()
            .any(|e| e.starts_with("Service.Make()[A.cs] -> Ticket[B.cs]")),
        "{got:?}"
    );
}

#[test]
fn test_invisible_type_named_like_the_head_does_not_hide_the_namespace() {
    let audio = mixer("Acme.Systems.Audio");
    let other = "namespace Other\n{\n    public class Audio { }\n}\n";
    for (body, want) in [
        (
            "Audio.Mixer.Reset();",
            "Mixer.Reset()[Audio.cs] EXTRACTED 1",
        ),
        (
            "Audio.Mixer.Instance.Play();",
            "Mixer.Play()[Audio.cs] INFERRED 0.85",
        ),
    ] {
        let c = net(body);
        let got = run_targets(&[("Audio.cs", &audio), ("Other.cs", other), ("Caller.cs", &c)]);
        assert_eq!(got, [want], "{body}");
    }
}

#[test]
fn test_local_initialised_from_a_member_of_a_typed_value_binds() {
    let model = "namespace M\n{\n    public class Look { public void Animate() { } }\n    public class Agent { public Look Look2 { get; set; } }\n}\n";
    for (members, params, body) in [
        ("", "Agent p", "var a = p.Look2; a.Animate();"),
        ("Agent p;", "", "var a = p.Look2; a?.Animate();"),
    ] {
        let c = format!(
            "using M;\nnamespace U\n{{\n    public class Caller\n    {{\n        {members}\n        public void Run({params})\n        {{\n            {body}\n        }}\n    }}\n}}\n"
        );
        let got = run_targets(&[("Model.cs", model), ("Caller.cs", &c)]);
        assert_eq!(got, ["Look.Animate()[Model.cs] INFERRED 0.85"], "{body}");
    }
}
