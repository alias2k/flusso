use super::*;

#[test]
fn each_session_sets_what_its_queries_read() {
    assert_eq!(statements(Session::Bare), None);
    let plain = statements(Session::Plain).unwrap_or_default();
    let builder = statements(Session::Builder).unwrap_or_default();
    for settings in [plain, builder] {
        assert!(
            settings.contains("SET DateStyle = 'ISO, MDY'"),
            "{settings}"
        );
        assert!(settings.contains("SET TimeZone = 'UTC'"), "{settings}");
        assert!(settings.ends_with("SELECT pg_backend_pid()"), "{settings}");
    }
    assert!(!plain.contains("extra_float_digits") && !plain.contains("bytea_output"));
    assert!(builder.contains("SET extra_float_digits = 2"), "{builder}");
    assert!(builder.contains("SET bytea_output = 'hex'"), "{builder}");
    assert!(
        !builder.contains("jit"),
        "a refused jit setting must not fail the batch: {builder}"
    );
    assert_eq!(NO_JIT, "SET jit = off");
}
