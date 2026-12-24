// Adapted from Graphify 0.9.133 (d5c5d9fa, #6085), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_php_member_call_self_bind_6081.py
//! PHP: a member call on another object never binds to the caller's own
//! method of that name; `$this->m()` still binds in the file.
mod compat133;
use compat133::*;

fn sites(files: &[(&str, &str)]) -> Vec<((String, String), (String, String))> {
    let result = run(files);
    id_pairs(&result, "calls")
        .into_iter()
        .map(|(s, t)| {
            (
                (label_of(&result, &s), source_of(&result, &s)),
                (label_of(&result, &t), source_of(&result, &t)),
            )
        })
        .collect()
}

#[test]
fn promoted_property_call_reaches_the_service_not_the_caller() {
    let found = sites(&[
        (
            "Service.php",
            "<?php\nnamespace App;\n\nfinal class Service\n{\n    public function post(int $id): int { return $id; }\n}\n",
        ),
        (
            "Controller.php",
            "<?php\nnamespace App;\n\nfinal class Controller\n{\n    public function __construct(private readonly Service $service) {}\n\n    public function post(int $id): int\n    {\n        return $this->service->post($id);\n    }\n}\n",
        ),
    ]);
    let post = |file: &str| (".post()".to_string(), file.to_string());
    assert_eq!(found, [(post("Controller.php"), post("Service.php"))]);
}

#[test]
fn untyped_receiver_gets_no_self_loop() {
    let found = sites(&[(
        "Controller.php",
        "<?php\nclass Controller\n{\n    public function post($client)\n    {\n        return $client->post();\n    }\n}\n",
    )]);
    assert!(found.iter().all(|(s, t)| s != t), "{found:?}");
}

#[test]
fn this_method_call_still_binds_in_file() {
    let found = sites(&[(
        "Controller.php",
        "<?php\nclass Controller\n{\n    public function post(): void { $this->helper(); }\n    private function helper(): void {}\n}\n",
    )]);
    assert!(
        found
            .iter()
            .any(|((s, _), (t, _))| s == ".post()" && t == ".helper()"),
        "{found:?}"
    );
}
