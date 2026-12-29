//! Mirrors upstream `tests/test_ruby_member_call_receivers.py` (Graphify
//! 0.9.134, #6319): a Ruby `x.m()` call binds by the class of `x`, never by
//! the method name alone.
mod compat133;
use compat133::*;
use std::collections::BTreeSet;

type Calls = BTreeSet<(String, String)>;

fn one(source: &str) -> Calls {
    id_pairs(&run(&[("a.rb", source)]), "calls")
}

fn owned(pairs: &[(&str, &str)]) -> Calls {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

const SERVICE: &str = r#"class Service
  def post(i)
    i
  end
end
"#;

#[test]
fn delegating_method_does_not_call_itself() {
    for body in [
        "@service.post(i)",
        "@service&.post(i)",
        "i.post(1)",
        "i.owner.post(1)",
        "[i].each { |x| x.post(1) }",
        "super.post(1)",
    ] {
        let calls = one(&format!(
            "{SERVICE}class Controller\n  def post(i)\n    {body}\n  end\nend\n"
        ));
        assert_eq!(calls, Calls::new(), "{body}");
    }
}

#[test]
fn typed_local_binds_to_its_class_in_the_same_file() {
    let calls = one(&format!(
        "{SERVICE}class Controller\n  def post(i)\n    s = Service.new\n    s.post(i)\n  end\nend\n"
    ));
    assert_eq!(
        calls,
        owned(&[
            ("a_controller_post", "a_service"),
            ("a_controller_post", "a_service_post"),
        ])
    );
}

#[test]
fn untyped_receiver_does_not_bind_to_a_same_named_method() {
    let calls = one(r#"class Basket
  def size
    1
  end
end
def total(items)
  items.size
end
"#);
    assert_eq!(calls, Calls::new());
}

#[test]
fn self_and_bare_calls_still_bind_and_recursion_is_kept() {
    let calls = one(r#"class Tree
  def walk(n)
    self.visit(n)
    mark(n)
    walk(n - 1)
  end
  def visit(n)
    n
  end
  def mark(n)
    n
  end
end
"#);
    assert_eq!(
        calls,
        owned(&[
            ("a_tree_walk", "a_tree_mark"),
            ("a_tree_walk", "a_tree_visit"),
            ("a_tree_walk", "a_tree_walk")
        ])
    );
}

#[test]
fn self_class_call_binds_to_a_singleton_method() {
    let calls = one(r#"class Base
  def self.shared
    1
  end
end
class Url < Base
  def self.escape(s)
    s
  end
  class << self
    def limit
      9
    end
  end
  def to_s
    self.class.escape(self.class.limit)
    self.class.shared
  end
end
"#);
    assert_eq!(
        calls,
        owned(&[
            ("a_url_to_s", "a_base_shared"),
            ("a_url_to_s", "a_url_escape"),
            ("a_url_to_s", "a_url_limit")
        ])
    );
}

#[test]
fn self_class_call_does_not_bind_to_an_instance_method() {
    let calls = one(r#"class Url
  def name
    self.class.name
  end
  def label
    self.class.name
  end
end
"#);
    assert_eq!(calls, Calls::new());
}

#[test]
fn instance_method_does_not_hide_an_inherited_singleton_method() {
    let calls = one(r#"class Base
  def self.limit
    9
  end
end
class Url < Base
  def limit
    self.class.limit
  end
end
"#);
    assert_eq!(calls, owned(&[("a_url_limit", "a_base_limit")]));
}

#[test]
fn own_singleton_method_wins_when_an_instance_method_shares_its_name() {
    let calls = one(r#"class Base
  def self.limit
    9
  end
end
class Url < Base
  def self.limit
    8
  end
  def limit
    1
  end
  def to_s
    self.class.limit
  end
end
"#);
    assert_eq!(calls, owned(&[("a_url_to_s", "a_url_limit")]));
}

#[test]
fn self_class_in_a_module_is_the_including_class() {
    let calls = one(r#"module Worker
  def self.settings
    1
  end
  def run
    self.class.settings
  end
end
"#);
    assert_eq!(calls, Calls::new());
}

#[test]
fn self_class_in_a_singleton_method_is_not_the_class_itself() {
    let calls = one(r#"class Url
  def self.limit
    9
  end
  def self.build
    self.class.limit
  end
end
"#);
    assert_eq!(calls, Calls::new());
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let user = "class Controller\n  def post(i)\n    s = Service.new\n    s.post(i)\n    @other.post(i)\n    self.class.limit\n  end\nend\n";
    let edited = format!("{user}# edited\n");
    matches_full_build(
        &[("service.rb", SERVICE), ("controller.rb", user)],
        &[
            &[("controller.rb", Some(&edited))],
            &[(
                "service.rb",
                Some("class Service\n  def self.post(i)\n    i\n  end\nend\n"),
            )],
            &[(
                "other.rb",
                Some("class Other\n  def post(i)\n    i\n  end\nend\n"),
            )],
        ],
    );
}
