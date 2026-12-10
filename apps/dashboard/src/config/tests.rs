#![allow(clippy::expect_used, reason = "a test fails on the step it names")]

use std::path::{Path, PathBuf};

use super::*;

const ONE_INSTANCE: &str = r#"
    [[instance]]
    name = "prod"
    public_url = "http://flusso-prod:9464"
    private_url = "https://flusso-prod:9465/flusso/"
"#;

fn parse(text: &str) -> Result<Config, ConfigError> {
    Config::parse(text, Path::new("/etc/dashboard"), Overrides::default())
}

#[test]
fn a_file_with_only_instances_takes_the_defaults() {
    let config = parse(ONE_INSTANCE).expect("parse the config");

    assert_eq!(config.listen, DEFAULT_LISTEN);
    assert_eq!(config.assets, Path::new("/etc/dashboard/dist"));
    let [instance] = config.instances.as_slice() else {
        panic!("one instance, got {:?}", config.instances);
    };
    assert_eq!(instance.name, "prod");
    assert_eq!(instance.public_url.as_str(), "http://flusso-prod:9464/");
    assert_eq!(
        instance.private_url.as_str(),
        "https://flusso-prod:9465/flusso/"
    );
}

#[test]
fn the_files_assets_are_taken_from_its_folder_and_an_overrides_from_the_working_directory() {
    let text = format!("listen = \"0.0.0.0:9000\"\nassets = \"web\"\n{ONE_INSTANCE}");

    let from_file = parse(&text).expect("parse the config");
    let overridden = Config::parse(
        &text,
        Path::new("/etc/dashboard"),
        Overrides {
            listen: Some("127.0.0.1:7000".parse().expect("an address")),
            assets: Some(PathBuf::from("build")),
        },
    )
    .expect("parse the config");

    assert_eq!(from_file.listen.to_string(), "0.0.0.0:9000");
    assert_eq!(from_file.assets, Path::new("/etc/dashboard/web"));
    assert_eq!(overridden.listen.to_string(), "127.0.0.1:7000");
    assert_eq!(overridden.assets, Path::new("build"));
}

#[test]
fn a_ca_file_is_taken_from_the_files_folder_and_none_by_default() {
    let relative = parse(&format!("ca_file = \"ca.pem\"\n{ONE_INSTANCE}")).expect("parse");
    let absolute = parse(&format!("ca_file = \"/certs/ca.pem\"\n{ONE_INSTANCE}")).expect("parse");

    assert_eq!(
        relative.ca_file.as_deref(),
        Some(Path::new("/etc/dashboard/ca.pem"))
    );
    assert_eq!(
        absolute.ca_file.as_deref(),
        Some(Path::new("/certs/ca.pem"))
    );
    assert_eq!(parse(ONE_INSTANCE).expect("parse").ca_file, None);
}

#[test]
fn an_unknown_key_is_refused() {
    let text = format!("listne = \"0.0.0.0:9000\"\n{ONE_INSTANCE}");

    assert!(matches!(parse(&text), Err(ConfigError::Parse(_))));
}

#[test]
fn a_file_without_an_instance_is_refused() {
    assert!(matches!(
        parse("listen = \"0.0.0.0:9000\""),
        Err(ConfigError::NoInstance)
    ));
}

#[test]
fn an_empty_or_repeated_name_is_refused() {
    let empty = ONE_INSTANCE.replace("\"prod\"", "\"\"");
    let repeated = format!("{ONE_INSTANCE}{ONE_INSTANCE}");

    assert!(matches!(parse(&empty), Err(ConfigError::EmptyName)));
    assert!(matches!(
        parse(&repeated),
        Err(ConfigError::DuplicateName { name }) if name == "prod"
    ));
}

#[test]
fn a_url_that_is_not_a_plain_http_base_is_refused() {
    for url in [
        "ftp://flusso-prod:9464",
        "http://flusso-prod:9464/?x=1",
        "http://flusso-prod:9464/#top",
        "http://admin:secret@flusso-prod:9464",
    ] {
        let text = ONE_INSTANCE.replace("http://flusso-prod:9464", url);

        assert!(
            matches!(
                parse(&text),
                Err(ConfigError::UnsupportedUrl {
                    key: "public_url",
                    ..
                })
            ),
            "{url} should be refused"
        );
    }
    let unparsable = ONE_INSTANCE.replace("http://flusso-prod:9464", "flusso-prod");
    assert!(matches!(
        parse(&unparsable),
        Err(ConfigError::InvalidUrl {
            key: "public_url",
            ..
        })
    ));
}
