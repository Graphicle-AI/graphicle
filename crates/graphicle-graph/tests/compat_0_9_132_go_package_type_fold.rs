// Adapted from Graphify 0.9.132 (ad6e4753, #6165), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_go_package_type_fold.py
//! An exported Go interface `Service` and the unexported struct `service`
//! implementing it share an id only because ids fold case; the package fold
//! keeps them apart.
mod compat132;
use compat132::*;
use std::path::Path;

#[test]
fn an_exported_interface_and_its_unexported_struct_stay_split() {
    let c = Corpus::new();
    let result = c.run(&[
        ("go.mod", "module example.com/m\n\ngo 1.22\n"),
        (
            "app/services/interfaces.go",
            "package services\n\ntype Service interface { Common() Common }\ntype Common interface { GetStore(id int64) error }\n",
        ),
        (
            "app/services/services.go",
            "package services\n\ntype service struct{ c Common }\nfunc (s *service) Common() Common { return s.c }\nfunc New() Service { return &service{} }\n",
        ),
        (
            "app/delivery/app.go",
            "package delivery\n\nimport \"example.com/m/app/services\"\n\nfunc NewApp(svc services.Service) { _ = svc.Common() }\n",
        ),
        (
            "app/other/services/x.go",
            "package services\n\ntype service struct{}\nfunc (s *service) Ping() {}\n",
        ),
    ]);
    let services = labelled(&result, "Service");
    let lowers = labelled(&result, "service");
    assert_eq!(services.len(), 1, "{services:?}");
    assert_eq!(lowers.len(), 2, "{lowers:?}");
    let mut names = lowers
        .iter()
        .map(|n| {
            Path::new(n["source_file"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        })
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["services.go", "x.go"]);
    let new_app = id_of(&result, "NewApp()");
    assert!(
        targets_from(&result, &new_app, "calls").contains(".Common()"),
        "{:?}",
        targets_from(&result, &new_app, "calls")
    );
}
