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
    let text = format!(
        "listen = \"0.0.0.0:9000\"\nassets = \"web\"\nca_file = \"file.pem\"\n{ONE_INSTANCE}"
    );

    let from_file = parse(&text).expect("parse the config");
    let overridden = Config::parse(
        &text,
        Path::new("/etc/dashboard"),
        Overrides {
            listen: Some("127.0.0.1:7000".parse().expect("an address")),
            assets: Some(PathBuf::from("build")),
            ca_file: Some(PathBuf::from("ca.pem")),
        },
    )
    .expect("parse the config");

    assert_eq!(from_file.listen.to_string(), "0.0.0.0:9000");
    assert_eq!(from_file.assets, Path::new("/etc/dashboard/web"));
    assert_eq!(overridden.listen.to_string(), "127.0.0.1:7000");
    assert_eq!(overridden.assets, Path::new("build"));
    assert_eq!(overridden.ca_file.as_deref(), Some(Path::new("ca.pem")));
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

const PUBLIC: &str = "http://flusso-prod:9464";
const PRIVATE: &str = "http://flusso-prod:9465";

fn given(public_url: Option<&str>, private_url: Option<&str>, name: Option<&str>) -> GivenInstance {
    GivenInstance {
        public_url: public_url.map(str::to_owned),
        private_url: private_url.map(str::to_owned),
        name: name.map(str::to_owned),
    }
}

/// A path holding nothing, in a folder that doesn't exist either.
fn no_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-folder/dashboard.toml")
}

/// A config file naming one instance, `dev`.
fn a_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("dashboard.example.toml")
}

fn load(path: &Path, instance: GivenInstance) -> Result<Config, ConfigError> {
    Config::load(path, instance, Overrides::default())
}

#[test]
fn both_urls_make_one_instance_with_no_file() {
    let config = load(&no_file(), given(Some(PUBLIC), Some(PRIVATE), None)).expect("load");

    let [instance] = config.instances.as_slice() else {
        panic!("one instance, got {:?}", config.instances);
    };
    assert_eq!(instance.name, DEFAULT_NAME);
    assert_eq!(instance.public_url.as_str(), "http://flusso-prod:9464/");
    assert_eq!(instance.private_url.as_str(), "http://flusso-prod:9465/");
    assert_eq!(config.listen, DEFAULT_LISTEN);
    assert_eq!(config.assets, Path::new(DEFAULT_ASSETS));
    assert_eq!(config.ca_file, None);
}

#[test]
fn a_given_instance_takes_the_given_name_and_overrides() {
    let config = Config::load(
        &no_file(),
        given(Some(PUBLIC), Some(PRIVATE), Some("prod")),
        Overrides {
            listen: Some("127.0.0.1:7000".parse().expect("an address")),
            assets: Some(PathBuf::from("build")),
            ca_file: Some(PathBuf::from("ca.pem")),
        },
    )
    .expect("load");

    assert_eq!(config.instances.first().expect("an instance").name, "prod");
    assert_eq!(config.listen.to_string(), "127.0.0.1:7000");
    assert_eq!(config.assets, Path::new("build"));
    assert_eq!(config.ca_file.as_deref(), Some(Path::new("ca.pem")));
}

#[test]
fn one_url_without_the_other_is_refused_naming_the_missing_one() {
    for path in [no_file(), a_file()] {
        for (instance, missing) in [
            (given(Some(PUBLIC), None, None), PRIVATE_URL),
            (given(None, Some(PRIVATE), Some("prod")), PUBLIC_URL),
        ] {
            let failure = load(&path, instance).expect_err("half an instance");

            assert!(
                failure.to_string().contains(&format!("{missing} is not")),
                "{failure}"
            );
        }
    }
}

#[test]
fn a_name_without_the_urls_is_refused() {
    for path in [no_file(), a_file()] {
        let failure = load(&path, given(None, None, Some("prod"))).expect_err("a name alone");

        assert!(matches!(failure, ConfigError::NameWithoutUrls));
        for variable in [NAME, PUBLIC_URL, PRIVATE_URL] {
            assert!(failure.to_string().contains(variable), "{failure}");
        }
    }
}

#[test]
fn both_urls_and_a_config_file_are_refused_naming_the_file_and_the_variables() {
    let failure =
        load(&a_file(), given(Some(PUBLIC), Some(PRIVATE), None)).expect_err("given twice");

    let text = failure.to_string();
    assert!(text.contains(&a_file().display().to_string()), "{text}");
    assert!(
        text.contains(PUBLIC_URL) && text.contains(PRIVATE_URL),
        "{text}"
    );
}

#[test]
fn a_folder_at_the_config_path_is_no_config_file() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"));

    assert!(load(folder, given(Some(PUBLIC), Some(PRIVATE), None)).is_ok());
    assert!(matches!(
        load(folder, GivenInstance::default()),
        Err(ConfigError::Unconfigured { .. })
    ));
}

#[test]
fn a_config_path_through_a_file_is_no_config_file_and_one_that_cant_be_read_stops_the_start() {
    let both = || given(Some(PUBLIC), Some(PRIVATE), None);
    let too_long = PathBuf::from("a".repeat(5000));

    assert!(load(&a_file().join("dashboard.toml"), both()).is_ok());
    assert!(matches!(
        load(&too_long, both()),
        Err(ConfigError::Read { .. })
    ));
}

#[test]
fn no_url_and_no_file_is_refused_naming_both_ways() {
    let failure = load(&no_file(), GivenInstance::default()).expect_err("nothing given");

    let text = failure.to_string();
    assert!(text.contains(&no_file().display().to_string()), "{text}");
    assert!(
        text.contains(PUBLIC_URL) && text.contains(PRIVATE_URL),
        "{text}"
    );
}

#[test]
fn no_url_and_a_file_reads_the_file() {
    let config = load(&a_file(), GivenInstance::default()).expect("load");

    assert_eq!(config.instances.len(), 1);
}

#[test]
fn a_given_url_that_is_not_a_plain_http_base_is_refused_naming_its_variable() {
    for bad in [
        "flusso-prod",
        "ftp://flusso-prod:9464",
        "http://flusso-prod:9464/?x=1",
        "http://flusso-prod:9464/#top",
        "http://admin:secret@flusso-prod:9464",
    ] {
        let public = load(&no_file(), given(Some(bad), Some(PRIVATE), None));
        let private = load(&no_file(), given(Some(PUBLIC), Some(bad), None));

        for (loaded, variable) in [(public, PUBLIC_URL), (private, PRIVATE_URL)] {
            let text = loaded.expect_err("a bad URL").to_string();
            assert!(text.starts_with(variable), "{text}");
            assert!(!text.contains("secret"), "a password in: {text}");
        }
    }
}

#[test]
fn an_empty_given_name_is_refused() {
    assert!(matches!(
        load(&no_file(), given(Some(PUBLIC), Some(PRIVATE), Some(""))),
        Err(ConfigError::EmptyGivenName)
    ));
}
