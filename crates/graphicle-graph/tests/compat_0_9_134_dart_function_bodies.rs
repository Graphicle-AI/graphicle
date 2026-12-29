//! Mirrors upstream `tests/test_dart_function_body_declarations.py` (Graphify
//! 0.9.134, #6320): statements inside a Dart function body are not
//! declarations of the file.
mod compat133;
use compat133::*;
use graphicle::extractors::dart::extract_dart;
use serde_json::Value;
use std::collections::BTreeSet;

const KEYWORDS: [&str; 5] = ["return", "await", "throw", "yield", "else"];

fn one(source: &str) -> Value {
    extract_dart(&Corpus::new().write("lib.dart", source)).unwrap()
}

fn by_relation(result: &Value, relation: &str) -> BTreeSet<String> {
    pairs(result, relation)
        .into_iter()
        .map(|(_, t)| t)
        .collect()
}

/// Every name of `yes` is defined, and none of `no`.
fn check(result: &Value, yes: &[&str], no: &[&str]) {
    let defined = by_relation(result, "defines");
    for name in yes {
        assert!(defined.contains(*name), "{name} missing: {defined:?}");
    }
    for name in no {
        assert!(!defined.contains(*name), "{name} defined: {defined:?}");
    }
}

#[test]
fn call_sites_in_a_top_level_function_are_not_definitions() {
    let r = one(r#"int run() {
  return compute(1);
}

Future<void> boot() async {
  await connect();
}
"#);
    check(&r, &["run", "boot"], &["compute", "connect"]);
    let labels = all_labels(&r);
    assert!(!labels.iter().any(|l| l == "compute" || l == "connect"));
}

#[test]
fn no_node_or_edge_for_a_statement_keyword() {
    let r = one(r#"int parse(String raw) {
  final value = int.tryParse(raw);
  if (value == null) {
    throw FormatException(raw);
  }
  return value;
}

Future<String> load(Future<String> pending) async {
  await pending;
  return pending;
}

Iterable<int> count(int n) sync* {
  yield n;
}

void fail(Object error) {
  throw error;
}
"#);
    let labels = all_labels(&r);
    assert!(
        !labels.iter().any(|l| KEYWORDS.contains(&l.as_str())),
        "{labels:?}"
    );
    assert!(
        !edges(&r)
            .iter()
            .any(|e| KEYWORDS.contains(&e["target"].as_str().unwrap()))
    );
}

#[test]
fn locals_of_a_top_level_function_stay_out_of_the_file() {
    let r = one(r#"void main() {
  final doubled = 2 * 2;
  var count = 0;
  String label = 'x';
  late Repo repo;
  AuthService? auth;
  jsonMap data = load();
  print(doubled + count);
}

void configure({required int retries}) {
  final attempts = retries + 1;
  void retryOnce(int n) {}
  retryOnce(attempts);
}
"#);
    // A nested local function is local to its body, like a local variable.
    check(
        &r,
        &["main", "configure"],
        &[
            "doubled",
            "count",
            "label",
            "repo",
            "auth",
            "data",
            "attempts",
            "retryOnce",
        ],
    );
    // The file still uses the types its locals are declared with: nullable,
    // or named in lowercase (legal Dart, if unusual).
    let referenced: BTreeSet<String> = by_relation(&r, "references")
        .iter()
        .map(|l| l.trim_end_matches('?').to_string())
        .collect();
    for name in ["Repo", "AuthService", "jsonMap"] {
        assert!(referenced.contains(name), "{name}: {referenced:?}");
    }
}

#[test]
fn a_string_in_a_function_header_does_not_make_it_a_type() {
    let r = one(r#"@Deprecated('Use the class Foo instead')
int old() {
  final local = 1;
  return compute(local);
}
"#);
    check(&r, &["old"], &["local", "compute"]);
}

#[test]
fn a_brace_inside_a_string_does_not_end_or_open_a_body() {
    let r = one(r#"void main() {
  print('{ not a block');
  final local = '}';
  final other = "${'{'}";
  final nested = "${f("{")}";
  final escaped = """a \""" b {""";
  final raw = r'\';
}

int afterMain() => 1;

class Later {
  int field = 0;
  void method() {}
}
"#);
    check(
        &r,
        &["main", "afterMain", "Later", "field", "method"],
        &["local", "other", "nested", "escaped", "raw"],
    );
}

/// A file cut off mid-body: the brace scan is not trusted, so nothing that the
/// indentation rule alone would keep is lost.
#[test]
fn unbalanced_braces_fall_back_to_the_indentation_rule() {
    let r = one(r#"const int limit = 3;

class Config {
  int retries = limit;
}

void main() {
  final x = 1;
"#);
    check(&r, &["limit", "Config", "retries", "main"], &[]);
}

/// Dart block comments nest; the comment stripper ends this one at the first
/// `*/`. The unmatched `(` must not turn the class body into a function body.
#[test]
fn a_stray_paren_left_by_the_comment_stripper_falls_back() {
    let r = one(r#"/* outer /* inner */ see (docs */
class Store {
  int count = 0;
  void reset() {}
}
"#);
    check(&r, &["Store", "count", "reset"], &[]);
}

#[test]
fn top_level_and_member_declarations_are_kept() {
    let r = one(r#"const int maxRetries = 3;
final registry = <String, int>{};

void main() {
  print(registry);
}

int afterMain() => maxRetries;

final handler = () {
  return 1;
};

@immutable
class Widget {
  final String title;
  static const int version = 2;
  Widget(this.title);

  String render() {
    final buffer = StringBuffer();
    return buffer.toString();
  }
}

mixin Logging on Widget {
  int level = 0;
  void log(String m) {}
}

enum Mode {
  fast,
  slow;

  final int weight = 1;
  bool isFast() => this == Mode.fast;
}

extension WidgetX on Widget {
  String shout() => title.toUpperCase();
}

extension<T> on List<T> {
  T firstOr(T fallback) => isEmpty ? fallback : first;
}

extension type Meters(int value) {
  Meters doubled() => Meters(value * 2);
}

class Counter extends Cubit<({bool loading, String? error})> {
  final int seed = 0;
  void reset() {}
}

final class $Closeable$Type extends JObjType<Closeable> {
  String get signature => r'Ljava/io/Closeable;';
}

String trailing() {
  return 'ok';
}
"#);
    check(
        &r,
        &[
            "Counter",
            "Logging",
            "Meters",
            "Mode",
            "Widget",
            "WidgetX",
            "afterMain",
            "doubled",
            "firstOr",
            "handler",
            "isFast",
            "level",
            "log",
            "main",
            "maxRetries",
            "registry",
            "render",
            "reset",
            "seed",
            "shout",
            "signature",
            "title",
            "trailing",
            "version",
            "weight",
        ],
        &[],
    );
}

const CALLER: &str = r#"import 'b.dart';

int run() {
  return compute(1);
}
"#;
const CALLEE: &str = r#"int compute(int x) {
  final doubled = x * 2;
  return doubled;
}
"#;

#[test]
fn a_call_site_does_not_twin_the_real_definition_across_files() {
    let r = run(&[("a.dart", CALLER), ("b.dart", CALLEE)]);
    assert!(
        node(&r, "compute")["source_file"]
            .as_str()
            .unwrap()
            .ends_with("b.dart")
    );
    let labels = all_labels(&r);
    assert!(
        !labels
            .iter()
            .any(|l| l == "doubled" || KEYWORDS.contains(&l.as_str())),
        "{labels:?}"
    );
}

/// The brace scan slices the text by offset: a file full of characters longer
/// than one byte must keep its declarations.
#[test]
fn text_outside_ascii_keeps_the_offsets() {
    let r = one(
        "// é 漢字 🦀\nconst String naïve = 'é { 🦀';\n\nvoid main() {\n  final local = '漢 }';\n}\n\nint après() => 1;\nint after() => 1;\n",
    );
    check(&r, &["main", "after"], &["local"]);
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    matches_full_build(
        &[("a.dart", CALLER), ("b.dart", "int other() => 1;\n")],
        &[
            &[("b.dart", Some(CALLEE))],
            &[("a.dart", Some("int run() => 2;\n"))],
        ],
    );
}
