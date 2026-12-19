//! Run this in a separate test binary so another test cannot warm the catalog.
use jsh::{command_catalog, value_builtins};
use once_cell::sync::Lazy;

#[test]
fn execution_does_not_build_discovery_tables_and_routes_agree() {
    assert!(Lazy::get(&value_builtins::VALUE_BUILTINS).is_none());
    for name in ["echo", "test", "source", ".", "range", "summarize", "math"] {
        assert!(command_catalog::is_builtin(name), "{name}");
    }
    for name in ["ls", "ps", "external", "", "Range"] {
        assert!(!command_catalog::is_builtin(name), "{name}");
    }
    for name in ["ls", "ps"] {
        assert!(value_builtins::is_value_aware_in_pipeline(name));
    }
    assert_eq!(
        jsh::shell::run_command("x=1; test \"$x\" -eq 1", "jsh", &[]),
        0
    );
    assert!(Lazy::get(&value_builtins::VALUE_BUILTINS).is_none());

    for command in command_catalog::entries() {
        assert_eq!(
            command_catalog::is_builtin(command.name),
            command.is_builtin(),
            "{}",
            command.name
        );
    }
}
