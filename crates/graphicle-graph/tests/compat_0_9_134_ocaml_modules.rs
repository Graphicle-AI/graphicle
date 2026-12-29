//! Mirrors the OCaml module cases of upstream `tests/test_ocaml.py` (Graphify
//! 0.9.134, #6317): definitions of one name in different modules stay apart,
//! and a call follows OCaml's scoping.
mod compat133;
use compat133::*;
use graphicle::extractors::ocaml::extract_ocaml;
use serde_json::Value;
use std::collections::BTreeSet;

fn one(name: &str, source: &str) -> Value {
    extract_ocaml(&Corpus::new().write(name, source))
}

/// Resolved (EXTRACTED) calls as ids relative to the file's own prefix.
fn resolved(r: &Value) -> BTreeSet<(String, String)> {
    let file = nodes(r)[0]["id"].as_str().unwrap();
    let prefix = file.strip_suffix("ml").unwrap_or(file);
    let short = |v: &Value| {
        let id = v.as_str().unwrap();
        id.strip_prefix(prefix).unwrap_or(id).to_string()
    };
    edges(r)
        .iter()
        .filter(|e| e["relation"] == "calls" && e["confidence"] == "EXTRACTED")
        .map(|e| (short(&e["source"]), short(&e["target"])))
        .collect()
}

fn owned(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

const SIBLINGS: &str = r#"module Circle = struct
  type t = Unit | Sized of float
  let create r = Sized r
  let double r = create (r *. 2.)
end

module Square = struct
  type t = Unit | Side of float
  let create s = Side s
  let double s = create (s *. 2.)
end

let run () = Square.create 1.
"#;

/// Every id was `<file>_<name>`, so `Circle.create` and `Square.create` were
/// one node and `Square.create ()` linked to the one in `Circle`.
#[test]
fn same_named_members_of_sibling_modules_stay_apart() {
    let r = one("s.ml", SIBLINGS);
    for (name, lines) in [
        ("t", ["L2", "L8"]),
        ("create", ["L3", "L9"]),
        ("double", ["L4", "L10"]),
        ("Unit", ["L2", "L8"]),
    ] {
        let found = labelled(&r, name);
        let at: BTreeSet<&str> = found
            .iter()
            .map(|n| n["source_location"].as_str().unwrap())
            .collect();
        assert_eq!(at, BTreeSet::from(lines), "{name}");
        let ids: BTreeSet<&str> = found.iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 2, "{name}");
    }
    assert_eq!(
        resolved(&r),
        owned(&[
            ("circle_double", "circle_create"),
            ("square_double", "square_create"),
            ("run", "square_create"),
        ])
    );
}

#[test]
fn interface_members_of_sibling_modules_stay_apart() {
    let r = one(
        "s.mli",
        "module A : sig val f : int end\nmodule B : sig val f : int end\n",
    );
    assert!(pairs(&r, "contains").is_superset(&owned(&[("A", "f"), ("B", "f")])));
    assert_eq!(labelled(&r, "f").len(), 2);
}

/// Only a definition inside a module gets a longer id.
#[test]
fn top_level_ids_are_unchanged() {
    let r = one(
        "s.ml",
        "type shape = Dot\nlet area x = x\nmodule M = struct end\n",
    );
    let file = nodes(&r)[0]["id"].as_str().unwrap();
    let stem = file.strip_suffix("_ml").unwrap();
    let ids: BTreeSet<&str> = nodes(&r)
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    for name in ["shape", "area", "m", "shape_dot"] {
        assert!(
            ids.contains(format!("{stem}_{name}").as_str()),
            "{name}: {ids:?}"
        );
    }
}

#[test]
fn names_that_normalize_alike_stay_apart() {
    let cases: &[(&str, &[&str])] = &[
        (
            r#"type t = int
let t = 1
"#,
            &["t", "t"],
        ),
        (
            r#"module Shape = struct end
let shape = 1
type shape = int
"#,
            &["Shape", "shape", "shape"],
        ),
        (
            r#"module type S = sig end
module S = struct end
"#,
            &["S", "S"],
        ),
        (
            r#"let f x = x
let f' x = f x
let _f x = x
"#,
            &["_f", "f", "f'"],
        ),
        (
            r#"class c = object val n = 1 method n = n end
"#,
            &["c", "n", "n"],
        ),
        (
            r#"let x = 1
let x = 2
"#,
            &["x"],
        ),
        (
            r#"module M : sig val f : int end = struct let f = 1 end
"#,
            &["M", "f"],
        ),
    ];
    for (src, expected) in cases {
        let mut labels = all_labels(&one("s.ml", src)).split_off(1);
        labels.sort();
        assert_eq!(labels, *expected, "{src}");
    }
}

/// An id salted to avoid a clash must not hash the absolute path.
#[test]
fn ids_do_not_depend_on_where_the_project_is() {
    let ids = || {
        let r = run(&[(
            "s.ml",
            "module M = struct type t = int let t = 1 let t' = 2 end\n",
        )]);
        let ids: BTreeSet<String> = nodes(&r)
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(nodes(&r).len(), 5);
        ids
    };
    let first = ids();
    assert_eq!(first, ids());
    assert_eq!(first.len(), 5);
}

const AB: &str = r#"module A = struct let f x = x let g x = x module Deep = struct let h x = x end end
module B = struct let f x = x let g x = x end
"#;

#[test]
fn calls_follow_ocaml_scoping() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "let run () = A.f 1; B.f 2",
            &[("run", "a_f"), ("run", "b_f")],
        ),
        ("let run () = A.Deep.h 1", &[("run", "a_deep_h")]),
        (
            r#"module X = B
let run () = X.f 1"#,
            &[("run", "b_f")],
        ),
        (
            r#"module X = A.Deep
let run () = X.h 1"#,
            &[("run", "a_deep_h")],
        ),
        (
            r#"module X = (B : S)
let run () = X.f 1"#,
            &[("run", "b_f")],
        ),
        (
            r#"module C = struct include B let z x = f x end
let run () = C.g 1"#,
            &[("c_z", "b_f"), ("run", "b_g")],
        ),
        (
            r#"module Make (K : Key) = struct let mk x = x end
module I = Make (Int)
let run () = I.mk 1"#,
            &[("run", "make_mk")],
        ),
        (
            r#"module Make = functor (K : Key) -> struct let mk x = x end
module I = Make (Int)
let run () = I.mk 1"#,
            &[("run", "make_mk")],
        ),
        ("let run () = let module Q = B in Q.f 1", &[("run", "b_f")]),
        (
            r#"open B
let run () = f 1"#,
            &[("run", "b_f")],
        ),
        (
            r#"open A
open B
let run () = f 1"#,
            &[("run", "b_f")],
        ),
        (
            r#"open A
let f x = x
let run () = f 1; g 1"#,
            &[("run", "a_g"), ("run", "f")],
        ),
        (
            r#"let f x = x
open A
let run () = f 1"#,
            &[("run", "a_f")],
        ),
        ("let run () = ignore B.[f 1]; g 1", &[("run", "b_f")]),
        (
            r#"let run () = let open B in f 1
let after () = f 1"#,
            &[("run", "b_f")],
        ),
        (
            r#"let run () = B.(f 1)
let after () = f 1"#,
            &[("run", "b_f")],
        ),
        (
            r#"module C = struct open B end
let run () = C.f 1"#,
            &[],
        ),
        (
            r#"let f x = x
module C = struct let run () = f 1 end"#,
            &[("c_run", "f")],
        ),
        (
            r#"let f x = x
module C = struct let f x = x let run () = f 1 end"#,
            &[("c_run", "c_f")],
        ),
        (
            r#"let f x = x
module C = struct let f x = f x end"#,
            &[("c_f", "f")],
        ),
        ("module C = struct let f x = f x end", &[]),
        ("module C = struct let rec f x = f x end", &[("c_f", "c_f")]),
        (
            "module C = struct let rec p x = q x and q x = p x end",
            &[("c_p", "c_q"), ("c_q", "c_p")],
        ),
        (
            "module C = struct let run () = late 1 let late x = x end",
            &[],
        ),
        (
            "module rec C : S = struct let run () = D.d 1 end and D : S = struct let d x = x end",
            &[("c_run", "d_d")],
        ),
        (
            r#"let f x = x
let run f = f 1
let after () = f 1"#,
            &[("after", "f")],
        ),
        (
            r#"let f x = x
let run () = let f = f 1 in f"#,
            &[("run", "f")],
        ),
        (
            r#"let f x = x
let run ?(f = f 1) () = f 2"#,
            &[("run", "f")],
        ),
        (
            r#"let f x = x
let run x = (match x with Some f -> 1 | None -> f 2)"#,
            &[("run", "f")],
        ),
        (
            r#"let f x = x
let run () = (let f = 1 in f); f 2"#,
            &[("run", "f")],
        ),
        (
            r#"let f x = x
let run { f = g } = f 1"#,
            &[("run", "f")],
        ),
        (
            r#"let f x = x
class c f = object method m = f 1 end
let after () = f 1"#,
            &[("after", "f")],
        ),
        (
            r#"open A
let run f = f 1"#,
            &[],
        ),
        ("let run f = A.(f 1)", &[("run", "a_f")]),
        ("let run f = let open A in f 1", &[("run", "a_f")]),
        ("let run f = A.f 1", &[("run", "a_f")]),
        (
            "let run f = let module L = struct let f x = x let go () = f 1 end in 1",
            &[("l_go", "l_f")],
        ),
        (
            r#"let run () = let module A = B in A.f 1
let after () = A.f 1"#,
            &[("after", "a_f"), ("run", "b_f")],
        ),
        (
            r#"let run (module A : S) = A.f 1
let after () = A.f 1"#,
            &[("after", "a_f")],
        ),
        ("let run x = let (module A) = x in A.f 1", &[]),
        ("let run () = Ext.f 1", &[]),
        (
            r#"module X = Ext
let run () = X.f 1"#,
            &[],
        ),
        (
            r#"module X = Ext.Make (B)
let run () = X.f 1"#,
            &[],
        ),
        ("module Make (B : S) = struct let run () = B.f 1 end", &[]),
        ("let run f = f 1", &[]),
        ("let run () = A.missing 1", &[]),
        (
            r#"type f = int
let run f = f 1"#,
            &[],
        ),
        (
            r#"module rec C : S = D and D : S = C
let run () = C.f 1"#,
            &[],
        ),
        (
            r#"module rec C : S = struct include D end and D : S = struct include C end
let run () = C.f 1"#,
            &[],
        ),
    ];
    let mut wrong = Vec::new();
    for (src, expected) in cases {
        let r = one("s.ml", &format!("{AB}{src}\n"));
        assert!(r.get("error").is_none(), "{src}: {r}");
        let found = resolved(&r);
        if found != owned(expected) {
            wrong.push(format!("{src}\n  found {found:?}\n  expected {expected:?}"));
        }
        let ids: BTreeSet<&str> = nodes(&r)
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        for e in edges(&r) {
            assert!(ids.contains(e["source"].as_str().unwrap()), "{src}: {e}");
            assert!(ids.contains(e["target"].as_str().unwrap()), "{src}: {e}");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A bare-name stub is later rewired onto a unique definition of that name, so
/// a call that is known not to reach this file's `f` must not leave one.
#[test]
fn unresolved_calls_do_not_point_back_at_this_file() {
    let r = one(
        "s.ml",
        "module A = struct let f x = x end\n\
         let by_param f = f 1\nlet external_ () = Ext.f 1\nlet cross () = Geo.area 1\n",
    );
    let stubs: BTreeSet<&str> = nodes(&r)
        .iter()
        .filter(|n| n["source_file"].as_str().unwrap_or("").is_empty())
        .map(|n| n["label"].as_str().unwrap())
        .collect();
    assert_eq!(stubs, BTreeSet::from(["Ext.f", "area"]));
}

/// Neither to this file's `f` nor, through a stub, to another file's.
#[test]
fn calls_to_parameters_and_locals_are_not_linked() {
    let sources = [
        "let run f = f 1",
        "let run ~f = f 1",
        "let run ~(f : int -> int) = f 1",
        "let run ?f () = f 1",
        "let run ~g:f = f 1",
        "let run ?(f = g) () = f 1",
        "let run (a, f) = f 1",
        "let run (x as f) = f 1",
        "let run { f; _ } = f 1",
        "let run { M.f; _ } = f 1",
        "let run { g = f } = f 1",
        "let run = fun f -> ignore 1; f 1",
        "let run = function Some f when f 1 -> f 2 | _ -> 3",
        "let run x = match x with (`A f | `B f) -> ignore 1; f 1",
        "let run () = try 1 with E f -> f 1",
        "let run () = let f x = x in ignore 1; f 1",
        "let run () = let rec f x = f x in f 1",
        "let run () = let (g, f) = 1 in f 1",
        "let run () = let g = 1 and f = 2 in f 1",
        "let run () = let* f = 1 in f 1",
        "let run f = List.iter (fun x -> f x) []",
        "let run f = let module L = struct let go () = f 1 end in 1",
        "class c f = object method m = f 1 end",
        "class c = fun f -> object method m = f 1 end",
        "class c x = let f = x in object method m = f 1 end",
        "class c = object val f = 1 method m = f 1 end",
        "class c = object method m f = f 1 end",
    ];
    let mut wrong = Vec::new();
    for before in ["", "let f x = x\n"] {
        for src in sources {
            let r = one("s.ml", &format!("{before}{src}\n"));
            assert!(r.get("error").is_none(), "{src}: {r}");
            if pairs(&r, "calls").iter().any(|(_, t)| t == "f") {
                wrong.push(format!("{before}{src}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn calling_a_parameter_does_not_reach_another_file() {
    let r = run(&[
        ("a.ml", "let apply f x = f x\nlet direct () = area 1\n"),
        ("b.ml", "let f x = x\nlet area x = x\n"),
    ]);
    assert_eq!(pairs(&r, "calls"), owned(&[("direct", "area")]));
}

/// The resolver runs on untrusted source: deep and wide module structures end.
#[test]
fn large_and_cyclic_sources_end() {
    let mut chain = String::from("module M0 = struct let f x = x end\n");
    for i in 1..3000 {
        chain.push_str(&format!("module M{i} = M{}\n", i - 1));
    }
    chain.push_str("let run () = M2999.f 1\n");
    assert!(one("s.ml", &chain).get("error").is_none());
    let mut opens = String::new();
    for i in 0..1500 {
        opens.push_str(&format!(
            "module N{i} = struct let f x = x end\nopen N{i}\n"
        ));
    }
    opens.push_str("let run () = f 1; g 2\n");
    let r = one("s.ml", &opens);
    assert!(r.get("error").is_none());
    assert_eq!(resolved(&r), owned(&[("run", "n1499_f")]));
    let including = |count: usize| {
        let mut source = String::from("module M0 = struct let f x = x end\n");
        for i in 1..count {
            source.push_str(&format!("module M{i} = struct include M{} end\n", i - 1));
        }
        source.push_str(&format!("let run () = M{}.f 1\n", count - 1));
        one("s.ml", &source)
    };
    assert_eq!(resolved(&including(100)), owned(&[("run", "m0_f")]));
    assert!(including(20_000).get("error").is_none());
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let user = "let go () = Geo.area 1\nlet apply f x = f x\n";
    let edited = format!("{user}(* edited *)\n");
    matches_full_build(
        &[
            ("shapes.ml", SIBLINGS),
            ("geo.ml", "let area x = x\nlet f x = x\n"),
            ("use.ml", user),
        ],
        &[
            &[("use.ml", Some(&edited))],
            &[(
                "shapes.ml",
                Some("module Circle = struct let create r = r end\n"),
            )],
            &[
                ("geo.ml", Some("module Inner = struct let area x = x end\n")),
                ("use.ml", Some(user)),
            ],
            &[("use.ml", Some(&edited))],
        ],
    );
}
