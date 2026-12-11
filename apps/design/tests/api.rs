//! Database-free integration test for the designer API: open a project, preview
//! a schema, save it back, and reopen — the round-trip every editor session
//! depends on. The catalog/validate endpoints need a live Postgres and are
//! exercised through the source crate's introspection e2e instead.

#![allow(clippy::unwrap_used, unused_crate_dependencies)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use config::ParseFrom;
use config::toml::ConfigToml;
use config::yaml::SchemaYaml;
use design::api::{self, FileOp, OpKind, PreviewRequest, SaveRequest};
use design::keep::ConfigIdentity;
use design::value::{MAX_DEPTH, ValueSlot};
use kernel::{IndexName, IndexSchema};

/// A unique scratch directory for this test process, seeded with the dev files.
fn fixture() -> PathBuf {
    keep_records_in_target();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("flusso-design-api-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("flusso.toml"),
        include_str!("../../../dev/flusso.toml"),
    )
    .unwrap();
    std::fs::write(
        dir.join("users.schema.yml"),
        include_str!("../../../dev/users.schema.yml"),
    )
    .unwrap();
    std::fs::write(
        dir.join("products.schema.yml"),
        include_str!("../../../dev/products.schema.yml"),
    )
    .unwrap();
    std::fs::write(
        dir.join("orders.schema.yml"),
        include_str!("../../../dev/orders.schema.yml"),
    )
    .unwrap();
    dir
}

#[test]
fn project_previews_saves_and_reopens() {
    let dir = fixture();
    let config_path = dir.join("flusso.toml");

    // Open.
    let project = api::load_project(&config_path).unwrap();
    assert_eq!(project.indexes.len(), 3);
    let orders = project.indexes.iter().find(|i| i.name == "orders").unwrap();
    assert!(orders.raw.is_some(), "load includes the raw file text");
    let schema = orders.schema.clone().unwrap();

    // Preview: derives a mapping + document and self-checks the generated YAML.
    let response = api::build_preview(
        Path::new("flusso.toml"),
        PreviewRequest {
            index: IndexName::try_new("orders").unwrap(),
            schema: schema.clone(),
            path: None,
            base: None,
            identity: None,
        },
    )
    .unwrap();
    assert!(
        response.parse_ok,
        "generated YAML must re-parse: {:?}",
        response.parse_error
    );
    assert!(response.preview.document.iter().any(|n| n.name == "items"));
    assert!(response.yaml.contains("- has_many: items"));

    // Save every index back (an Upsert per file): the model is unchanged, so
    // every file keeps its text and nothing is written.
    let save = SaveRequest {
        config: project.config.clone(),
        ops: project
            .indexes
            .iter()
            .map(|i| FileOp {
                kind: OpKind::Upsert,
                index: IndexName::try_new(&i.name).unwrap(),
                path: PathBuf::from(&i.schema_path),
                from: None,
                schema: i.schema.clone(),
                base: None,
                identity: None,
            })
            .collect(),
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    let written = save_project(&config_path, save).unwrap();
    assert!(written.written.is_empty(), "{:?}", written.written);
    assert!(written.moved.is_empty());

    // Reopen: the files load and resolve to the same mapping.
    let reopened = api::load_project(&config_path).unwrap();
    let reorders = reopened
        .indexes
        .iter()
        .find(|i| i.name == "orders")
        .unwrap()
        .schema
        .clone()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        serde_json::to_value(&reorders).unwrap(),
    );

    // Saving the reopened project again writes nothing either.
    let resave = SaveRequest {
        config: reopened.config.clone(),
        ops: reopened
            .indexes
            .iter()
            .map(|i| FileOp {
                kind: OpKind::Upsert,
                index: IndexName::try_new(&i.name).unwrap(),
                path: PathBuf::from(&i.schema_path),
                from: None,
                schema: i.schema.clone(),
                base: None,
                identity: None,
            })
            .collect(),
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    let again = save_project(&config_path, resave).unwrap();
    assert!(
        again.written.is_empty(),
        "re-saving unchanged files writes nothing: {:?}",
        again.written
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// `--config`'s help: the file is created on the first save.
#[test]
fn a_folder_with_no_config_opens_empty_and_the_first_save_writes_it() {
    let dir = own_fixture("no-config");
    for file in files(&dir).keys() {
        std::fs::remove_file(dir.join(file)).unwrap();
    }
    let config_path = dir.join("flusso.toml");

    let project = api::open_project(&config_path).unwrap();
    assert!(project.indexes.is_empty());
    assert_eq!(
        project.digests,
        BTreeMap::from([("flusso.toml".to_owned(), None)])
    );

    let request = || SaveRequest {
        config: ConfigToml::try_parse(include_str!("../../../dev/flusso.toml")).unwrap(),
        ops: ["users", "products", "orders"]
            .map(|index| {
                op(
                    OpKind::Upsert,
                    index,
                    &format!("{index}.schema.yml"),
                    None,
                    index,
                )
            })
            .into(),
        digests: project.digests.clone(),
        skip: Vec::new(),
        identity: None,
    };
    assert_eq!(api::diff_project(&config_path, request()).unwrap().len(), 4);
    api::save_project(&config_path, request()).unwrap();

    let saved = api::open_project(&config_path).unwrap();
    assert_eq!(saved.indexes.len(), 3);
    assert!(saved.indexes.iter().all(|index| index.error.is_none()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_folder_that_is_not_there_is_not_an_empty_project() {
    let gone = own_fixture("gone");
    std::fs::remove_dir_all(&gone).unwrap();

    let error = api::open_project(&gone.join("flusso.toml"))
        .unwrap_err()
        .to_string();

    assert!(error.contains(&gone.display().to_string()), "{error}");
    assert!(error.contains("folder"), "{error}");
}

/// What a container sees of a schema file it has no mount for.
#[test]
fn an_unreadable_schema_outside_the_folder_says_so() {
    let dir = own_fixture("outside");
    for (path, outside) in [
        ("../not-mounted/users.schema.yml", true),
        ("/not-mounted/users.schema.yml", true),
        ("not-there.schema.yml", false),
    ] {
        let config = config_with(
            &api::load_project(&dir.join("flusso.toml")).unwrap().config,
            &[("users", path)],
        );
        let text = toml::to_string(&config).unwrap();
        std::fs::write(dir.join("flusso.toml"), text).unwrap();

        let project = api::load_project(&dir.join("flusso.toml")).unwrap();
        let users = project.indexes.iter().find(|i| i.name == "users").unwrap();
        let error = users.error.as_deref().unwrap();

        assert!(error.contains(path.trim_start_matches("../")), "{error}");
        assert_eq!(
            error.contains("lies outside the config's folder"),
            outside,
            "{error}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A save of a schema file in the config's folder and one beside it, with
/// either folder read-only.
#[cfg(unix)]
#[test]
fn a_failed_save_says_outside_only_of_the_file_it_failed_on() {
    use std::os::unix::fs::PermissionsExt;

    let dir = own_fixture("outside-save");
    let project = dir.join("project");
    for folder in ["project/inside", "beside"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    let allow = |folder: &str, mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(dir.join(folder), mode).unwrap();
    };
    let schemas = [
        ("users", "inside/users.schema.yml"),
        ("products", "../beside/products.schema.yml"),
    ];
    for (index, path) in schemas {
        std::fs::copy(dir.join(format!("{index}.schema.yml")), project.join(path)).unwrap();
    }
    std::fs::copy(
        dir.join("orders.schema.yml"),
        project.join("orders.schema.yml"),
    )
    .unwrap();
    let mut config = api::load_project(&dir.join("flusso.toml")).unwrap().config;
    config = config_with(&config, &schemas);
    std::fs::write(
        project.join("flusso.toml"),
        toml::to_string(&config).unwrap(),
    )
    .unwrap();
    let config_path = project.join("flusso.toml");

    for (folder, outside) in [("project/inside", false), ("beside", true)] {
        allow(folder, 0o555);
        if std::fs::write(dir.join(folder).join("root"), "").is_ok() {
            return;
        }
        let page = api::open_project(&config_path).unwrap();
        let ops = schemas.map(|(index, path)| op(OpKind::Upsert, index, path, None, index));

        let error = api::save_project(
            &config_path,
            SaveRequest {
                config: page.config,
                ops: ops.into(),
                digests: page.digests,
                skip: Vec::new(),
                identity: None,
            },
        )
        .unwrap_err()
        .to_string();
        allow(folder, 0o755);

        assert!(error.contains("schema.yml"), "{error}");
        assert_eq!(
            error.contains("outside the config's folder"),
            outside,
            "{error}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_save_in_a_folder_this_user_may_not_write_names_the_user() {
    use std::os::unix::fs::PermissionsExt;

    let dir = own_fixture("read-only");
    let allow = |mode| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(0o555);
    if std::fs::write(dir.join("root"), "").is_ok() {
        return;
    }
    let project = api::open_project(&dir.join("flusso.toml")).unwrap();

    let error = api::save_project(
        &dir.join("flusso.toml"),
        SaveRequest {
            config: project.config,
            ops: vec![op(
                OpKind::Upsert,
                "users",
                "users.schema.yml",
                None,
                "users: 1",
            )],
            digests: project.digests,
            skip: Vec::new(),
            identity: None,
        },
    )
    .unwrap_err()
    .to_string();
    allow(0o755);

    assert!(error.contains(&dir.display().to_string()), "{error}");
    assert!(error.contains("--user"), "{error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A move into a fresh subfolder creates it; moving the file back out prunes
/// the now-empty subfolder. The old path is never left orphaned.
#[test]
fn save_moves_and_prunes() {
    let dir = own_fixture("prune");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let users_old = dir.join("users.schema.yml");

    let moved = SaveRequest {
        config: config_with(&project.config, &[("users", "nested/moved.schema.yml")]),
        ops: vec![op(
            OpKind::Move,
            "users",
            "nested/moved.schema.yml",
            Some("users.schema.yml"),
            "users: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    let resp = save_project(&config_path, moved).unwrap();
    assert!(
        dir.join("nested/moved.schema.yml").exists(),
        "moved file at new path"
    );
    assert!(!users_old.exists(), "old path gone after a move");
    assert_eq!(resp.moved.len(), 1);

    let back = SaveRequest {
        config: project.config.clone(),
        ops: vec![op(
            OpKind::Move,
            "users",
            "users.schema.yml",
            Some("nested/moved.schema.yml"),
            "users: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    let resp = save_project(&config_path, back).unwrap();
    assert!(!dir.join("nested").exists(), "emptied folder pruned");
    assert!(resp.pruned.iter().any(|p| p.ends_with("nested")));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn parse_round_trips_generated_yaml_and_reports_errors() {
    // A generated schema parses back to the same model (the Code editor's
    // live sync relies on this identity)…
    let yaml = include_str!("../../../dev/users.schema.yml");
    let parsed = api::parse_index(&api::ParseRequest { yaml: yaml.into() });
    let schema = parsed.schema.expect("dev schema parses");
    assert!(parsed.error.is_none());
    let regenerated = design::codegen::schema_to_yaml(&schema).unwrap();
    let reparsed = api::parse_index(&api::ParseRequest { yaml: regenerated });
    assert!(reparsed.error.is_none());
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        serde_json::to_value(reparsed.schema.expect("regenerated YAML parses")).unwrap(),
    );

    // …a top-level syntax error carries a trustworthy source location…
    let bad = api::parse_index(&api::ParseRequest {
        yaml: "fields:\n- integer: id\n   required: false".into(),
    });
    assert!(bad.schema.is_none());
    assert!(bad.error.is_some());
    assert!(bad.location.is_some(), "syntax errors report line/column");

    // …and a field-scoped error names the field structurally instead (its
    // reported position would be wrong — see the parser).
    let field = api::parse_index(&api::ParseRequest {
        yaml: "version: 1\ntable: t\nfields:\n- keyword: x\n  required: trues".into(),
    });
    assert!(field.schema.is_none());
    assert!(field.location.is_none());
    assert_eq!(field.type_tag.as_deref(), Some("keyword"));
    assert_eq!(field.field.as_deref(), Some("x"));
}

/// `list_dirs` enumerates subfolders (forward-slash, recursive) and skips hidden
/// dirs and the usual build/vendor noise — it backs the schema-folder picker.
#[test]
fn an_aggregate_input_is_checked_by_the_loader_s_parser() {
    let check = |input: &str| {
        api::check_expression(&api::ExpressionRequest {
            input: input.into(),
        })
    };

    let plain = check(" Amount ");
    assert!(plain.error.is_none());
    assert_eq!(plain.columns, ["amount"]);

    let product = check("quantity*(unit_price - 1.5 * quantity)");
    assert!(product.error.is_none());
    assert_eq!(product.columns, ["quantity", "unit_price"]);

    let bad = check("quantity *");
    assert!(bad.columns.is_empty());
    let error = bad.error.expect("a malformed input reports an error");
    assert_eq!((error.code, error.position), ("expected_operand", 11));

    let error = check("a % b")
        .error
        .expect("an unknown character is refused");
    assert_eq!(
        (error.code, error.detail.as_deref()),
        ("unexpected_character", Some("%"))
    );
}

#[test]
fn list_dirs_walks_subfolders_and_skips_noise() {
    let dir = fixture();
    std::fs::create_dir_all(dir.join("schemas/nested")).unwrap();
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();

    let dirs = api::list_dirs(&dir.join("flusso.toml"));
    assert!(dirs.contains(&"schemas".to_string()));
    assert!(dirs.contains(&"schemas/nested".to_string()));
    assert!(
        !dirs
            .iter()
            .any(|d| d.starts_with(".hidden") || d.starts_with("node_modules")),
        "hidden and vendor dirs are skipped: {dirs:?}",
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// The preview compiles the schema's scripts: a broken one comes back with its
/// field and position, and input-only fields are left out of the document tree.
#[test]
fn preview_reports_script_compile_errors_and_drops_input_only_fields() {
    let yaml = "version: 1\ntable: products\nprimary_key: id\nfields:\n  \
                - integer: id\n    required: true\n  \
                - keyword: sku\n    required: true\n    emit: false\n  \
                - keyword: label\n    required: true\n    script: |\n      let a = 1;\n      a +\n";
    let schema = api::parse_index(&api::ParseRequest {
        yaml: yaml.to_owned(),
    })
    .schema
    .unwrap();
    let response = api::build_preview(
        Path::new("flusso.toml"),
        PreviewRequest {
            index: IndexName::try_new("products").unwrap(),
            schema,
            path: None,
            base: None,
            identity: None,
        },
    )
    .unwrap();
    assert_eq!(response.script_errors.len(), 1);
    let error = &response.script_errors[0];
    assert_eq!(error.field, "label");
    assert!(error.line.is_some(), "{error:?}");
    let names: Vec<&str> = response
        .preview
        .document
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(names, ["id", "label"]);
}

/// A schema whose YAML parses back as another schema fails the self-check and
/// names the field: a `Double` constant (what the inspector used to post for
/// `1e21`) reads back as a `Decimal`.
#[test]
fn preview_fails_when_the_yaml_reads_back_as_another_schema() {
    use config::yaml::SchemaYaml;
    use kernel::{FieldSource, GenericValue, IndexSchema, ParseFrom};

    let preview = |value: GenericValue| {
        let mut schema = IndexSchema::try_from(
            SchemaYaml::try_parse(
                "version: 1\ntable: t\nprimary_key: id\nfields:\n- constant: big\n  value: 1\n",
            )
            .unwrap(),
        )
        .unwrap();
        schema.fields[0].source = FieldSource::Constant(value);
        api::build_preview(
            Path::new("flusso.toml"),
            PreviewRequest {
                index: IndexName::try_new("t").unwrap(),
                schema,
                path: None,
                base: None,
                identity: None,
            },
        )
        .unwrap()
    };
    let response = preview(GenericValue::Double(1e21));
    assert!(!response.parse_ok);
    assert_eq!(response.differs_at.as_deref(), Some("big"));
    assert!(response.parse_error.is_none());

    let same = preview(GenericValue::Decimal(
        "1000000000000000000000".parse().unwrap(),
    ));
    assert!(same.parse_ok, "{:?}", same.differs_at);
}

#[test]
fn a_typed_value_is_read_as_its_saved_file_reads_it() {
    let read_in = |text: &str, slot: ValueSlot| {
        serde_json::to_value(api::read_value(&api::ValueRequest {
            text: text.to_owned(),
            slot,
        }))
        .unwrap()
    };
    let read = |text: &str| read_in(text, ValueSlot::Constant);
    assert_eq!(
        read("9007199254740993"),
        serde_json::json!({ "value": { "BigInt": 9_007_199_254_740_993_i64 } })
    );
    assert_eq!(
        read("1e-7"),
        serde_json::json!({ "value": { "Decimal": "0.0000001" } })
    );
    assert_eq!(
        read("1.5e300"),
        serde_json::json!({ "error": { "code": "out_of_range", "number": "1.5e300" } })
    );
    assert_eq!(
        read("[1,"),
        serde_json::json!({ "error": { "code": "syntax", "position": 4 } })
    );
    assert_eq!(
        read("1e3"),
        serde_json::json!({ "value": { "Decimal": "1000.0" }, "saved_as": "1000.0" })
    );
    assert_eq!(
        read(&"[".repeat(500)),
        serde_json::json!({ "error": { "code": "too_deep", "limit": MAX_DEPTH } })
    );
    assert_eq!(
        read_in("[1]", ValueSlot::Default),
        serde_json::json!({ "error": { "code": "not_scalar" } })
    );
    assert_eq!(
        read_in("[1]", ValueSlot::Option),
        serde_json::json!({ "value": { "Array": [{ "BigInt": 1 }] } })
    );
    assert_eq!(
        read_in(" 5 ", ValueSlot::Option),
        serde_json::json!({ "value": { "BigInt": 5 }, "saved_as": "5" })
    );
}

/// The deepest value `/api/value` accepts, in a field ten joins deep, passes
/// through the same JSON bodies preview, diff and save read (serde_json's
/// recursion limit) and is written to a file that reads back the same.
#[test]
fn the_deepest_accepted_value_previews_diffs_and_saves_ten_joins_deep() {
    const JOINS: usize = 10;
    let text = r#"[{"a": "#.repeat(MAX_DEPTH / 2) + "1" + "}]".repeat(MAX_DEPTH / 2).as_str();
    let accepted = serde_json::to_value(api::read_value(&api::ValueRequest {
        text,
        slot: ValueSlot::Constant,
    }))
    .unwrap();
    let value = accepted.get("value").cloned().unwrap();

    let mut yaml = String::from("version: 1\ntable: t0\nprimary_key: id\nfields:\n");
    for level in 1..=JOINS {
        let pad = "  ".repeat(level - 1);
        yaml.push_str(&format!(
            "{pad}- has_many: l{level}\n{pad}  table: t{level}\n{pad}  foreign_key: parent_id\n{pad}  primary_key: id\n{pad}  fields:\n"
        ));
    }
    let pad = "  ".repeat(JOINS);
    yaml.push_str(&format!("{pad}- constant: deep\n{pad}  value: null\n"));
    let mut schema = serde_json::to_value(
        kernel::IndexSchema::try_from(config::yaml::SchemaYaml::try_parse(&yaml).unwrap()).unwrap(),
    )
    .unwrap();
    let mut field = schema.pointer_mut("/fields/0").unwrap();
    for _ in 1..JOINS {
        field = field.pointer_mut("/source/relation/join/fields/0").unwrap();
    }
    *field
        .pointer_mut("/source/relation/join/fields/0/source/constant")
        .unwrap() = value.clone();

    let preview: PreviewRequest =
        serde_json::from_str(&serde_json::json!({ "index": "deep", "schema": schema }).to_string())
            .unwrap();
    let response = api::build_preview(Path::new("flusso.toml"), preview).unwrap();
    assert!(response.parse_ok, "{:?}", response.parse_error);

    let dir = fixture();
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let body = serde_json::json!({
        "digests": seen(),
        "config": config_with(&project.config, &[("deep", "deep.schema.yml")]),
        "ops": [{ "kind": "upsert", "index": "deep", "path": "deep.schema.yml", "schema": schema }],
    })
    .to_string();
    let diff: SaveRequest = serde_json::from_str(&body).unwrap();
    assert!(
        diff_project(&config_path, diff)
            .unwrap()
            .iter()
            .any(|d| d.changed)
    );
    let save: SaveRequest = serde_json::from_str(&body).unwrap();
    save_project(&config_path, save).unwrap();
    let written = std::fs::read_to_string(dir.join("deep.schema.yml")).unwrap();
    let reread = serde_json::to_value(
        kernel::IndexSchema::try_from(config::yaml::SchemaYaml::try_parse(&written).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reread, schema);
    std::fs::remove_dir_all(&dir).ok();
}

/// A scratch copy of the dev project of its own, for a test that rewrites files.
fn own_fixture(tag: &str) -> PathBuf {
    keep_records_in_target();
    let shared = fixture();
    let dir = shared.with_file_name(format!("flusso-design-api-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in [
        "flusso.toml",
        "users.schema.yml",
        "products.schema.yml",
        "orders.schema.yml",
    ] {
        std::fs::copy(shared.join(file), dir.join(file)).unwrap();
    }
    // `x/../a.yml` spells `a.yml` only while `x` exists.
    std::fs::create_dir_all(dir.join("x")).unwrap();
    dir
}

/// An op writing [`tagged`]`(tag)`.
fn op(kind: OpKind, index: &str, path: &str, from: Option<&str>, tag: &str) -> FileOp {
    let text = tagged(tag);
    FileOp {
        kind,
        index: IndexName::try_new(index).unwrap(),
        path: PathBuf::from(path),
        from: from.map(PathBuf::from),
        schema: Some(schema_of(&text)),
        base: Some(text),
        identity: None,
    }
}

/// A schema file that loads, told apart from others by its `tag` comment.
fn tagged(tag: &str) -> String {
    format!(
        "# {}\nversion: 1\ntable: t\nprimary_key: id\nfields:\n  - keyword: id\n    required: true\n",
        tag.trim_end()
    )
}

fn schema_of(text: &str) -> IndexSchema {
    IndexSchema::try_from(SchemaYaml::try_parse(text).unwrap()).unwrap()
}

/// `config` with each `(name, schema path)` set: an existing index's path
/// changed, or a new index appended.
fn config_with(config: &ConfigToml, paths: &[(&str, &str)]) -> ConfigToml {
    let mut value = serde_json::to_value(config).unwrap();
    let entries = value["index"].as_array_mut().unwrap();
    for (name, path) in paths {
        match entries.iter_mut().find(|e| e["name"] == *name) {
            Some(entry) => entry["schema"] = (*path).into(),
            None => {
                entries.push(serde_json::json!({ "name": name, "schema": path, "enabled": true }))
            }
        }
    }
    serde_json::from_value(value).unwrap()
}

/// Every file in the fixture project, by name, with its content.
fn files(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path()).unwrap(),
            )
        })
        .collect()
}

/// `request` is refused by both the review and the save, and the project's
/// files are left exactly as they were.
fn refused(dir: &Path, request: impl Fn() -> SaveRequest) {
    let config_path = dir.join("flusso.toml");
    let before = files(dir);
    assert!(diff_project(&config_path, request()).is_err());
    assert!(save_project(&config_path, request()).is_err());
    assert_eq!(files(dir), before);
}

/// Two ops writing different content to one file would leave it holding one
/// index's schema under another's name (issue #270): the plan is refused and
/// nothing is written.
#[test]
fn a_save_refuses_two_different_writes_to_one_file() {
    let dir = own_fixture("clash");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    refused(&dir, || SaveRequest {
        config: project.config.clone(),
        ops: vec![
            op(
                OpKind::Upsert,
                "orders",
                "orders.schema.yml",
                None,
                "a: 1\n",
            ),
            op(
                OpKind::Upsert,
                "orders",
                "./orders.schema.yml",
                None,
                "b: 2\n",
            ),
        ],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });
    std::fs::remove_dir_all(&dir).ok();
}

/// Two names that differ only by case or surrounding spaces are one index
/// name: the config would not load, so it is never written.
#[test]
fn a_save_refuses_two_indexes_with_one_normalized_name() {
    let dir = own_fixture("dup-names");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    for spelling in ["orders", "Orders", "orders ", " ORDERS"] {
        let mut config = serde_json::to_value(&project.config).unwrap();
        config["index"][0]["name"] = spelling.into();
        let config: ConfigToml = serde_json::from_value(config).unwrap();
        refused(&dir, || SaveRequest {
            config: config.clone(),
            ops: vec![op(
                OpKind::Move,
                "orders",
                "orders.schema.yml",
                Some("users.schema.yml"),
                "x: 1\n",
            )],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        });
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// An index pointed at another index's file, however the path is spelled,
/// can't write it: the other index's schema would be lost (issue #270).
#[test]
fn a_save_refuses_to_write_another_index_s_file() {
    let dir = own_fixture("other-file");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    for path in [
        "orders.schema.yml",
        "./orders.schema.yml",
        "x/../orders.schema.yml",
    ] {
        for kind in [OpKind::Upsert, OpKind::Move] {
            refused(&dir, || SaveRequest {
                config: config_with(&project.config, &[("users", path)]),
                ops: vec![op(
                    kind,
                    "users",
                    path,
                    Some("users.schema.yml"),
                    "users: 1\n",
                )],
                skip: Vec::new(),
                identity: None,
                digests: seen(),
            });
        }
        refused(&dir, || SaveRequest {
            config: project.config.clone(),
            ops: vec![op(OpKind::Upsert, "users", path, None, "users: 1\n")],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        });
    }
    refused(&dir, || SaveRequest {
        config: project.config.clone(),
        ops: vec![op(
            OpKind::Upsert,
            "nowhere",
            "nowhere.schema.yml",
            None,
            "x: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });
    std::fs::remove_dir_all(&dir).ok();
}

/// Two indexes sharing a file both write it, with the same content, or the
/// save is refused.
#[test]
fn a_shared_file_is_written_only_by_every_index_that_uses_it() {
    let dir = own_fixture("shared");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let config = config_with(&project.config, &[("copy", "./users.schema.yml")]);
    refused(&dir, || SaveRequest {
        config: config.clone(),
        ops: vec![op(
            OpKind::Upsert,
            "copy",
            "users.schema.yml",
            None,
            "x: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });
    let both = SaveRequest {
        config,
        ops: vec![
            op(OpKind::Upsert, "users", "users.schema.yml", None, "x: 1\n"),
            op(OpKind::Upsert, "copy", "./users.schema.yml", None, "x: 1\n"),
        ],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    save_project(&config_path, both).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("users.schema.yml")).unwrap(),
        tagged("x: 1")
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A schema op never replaces or moves the config file.
#[test]
fn a_save_refuses_a_schema_op_on_the_config_file() {
    let dir = own_fixture("config-path");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    for path in ["flusso.toml", "./flusso.toml", "x/../flusso.toml"] {
        for kind in [OpKind::Upsert, OpKind::Move] {
            refused(&dir, || SaveRequest {
                config: config_with(&project.config, &[("users", path)]),
                ops: vec![op(
                    kind,
                    "users",
                    path,
                    Some("users.schema.yml"),
                    "users: 1\n",
                )],
                skip: Vec::new(),
                identity: None,
                digests: seen(),
            });
        }
        refused(&dir, || SaveRequest {
            config: config_with(&project.config, &[("users", "people.schema.yml")]),
            ops: vec![op(
                OpKind::Move,
                "users",
                "people.schema.yml",
                Some(path),
                "users: 1\n",
            )],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        });
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// There is no delete op, and a move never takes a file outside the project
/// as its source: it is not the index's own file.
#[test]
fn a_save_removes_nothing_outside_the_project() {
    let dir = own_fixture("outside");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let victim = dir.with_file_name(format!(
        "{}-victim.txt",
        dir.file_name().unwrap().to_string_lossy()
    ));
    std::fs::write(&victim, "keep\n").unwrap();
    let victim_rel = format!("../{}", victim.file_name().unwrap().to_string_lossy());

    let delete = serde_json::json!({
        "digests": seen(),
        "config": project.config,
        "ops": [{ "kind": "delete", "index": "users", "path": victim_rel }],
    });
    assert!(serde_json::from_value::<SaveRequest>(delete).is_err());

    let moved = || SaveRequest {
        config: project.config.clone(),
        ops: vec![op(
            OpKind::Move,
            "users",
            "users.schema.yml",
            Some(&victim_rel),
            "users: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    refused(&dir, moved);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n");

    std::fs::remove_file(&victim).ok();
    std::fs::remove_dir_all(&dir).ok();
}

/// A move whose source an index of the config still uses keeps that file:
/// swapping two files' contents, or moving an index off a file a new index
/// takes, loses neither.
#[test]
fn a_move_never_removes_a_file_an_index_uses() {
    let dir = own_fixture("swap");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();

    let swap = || SaveRequest {
        config: config_with(
            &project.config,
            &[
                ("orders", "products.schema.yml"),
                ("products", "orders.schema.yml"),
            ],
        ),
        ops: vec![
            op(
                OpKind::Move,
                "orders",
                "products.schema.yml",
                Some("orders.schema.yml"),
                "orders: 1\n",
            ),
            op(
                OpKind::Move,
                "products",
                "orders.schema.yml",
                Some("products.schema.yml"),
                "products: 1\n",
            ),
        ],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    let diffs = diff_project(&config_path, swap()).unwrap();
    assert!(diffs.iter().all(|d| d.op == api::DiffOp::Write));
    save_project(&config_path, swap()).unwrap();
    assert_eq!(read("products.schema.yml"), tagged("orders: 1"));
    assert_eq!(read("orders.schema.yml"), tagged("products: 1"));

    let project = api::load_project(&config_path).unwrap();
    let replaced = SaveRequest {
        config: config_with(
            &project.config,
            &[
                ("users", "archive/users.schema.yml"),
                ("fresh", "users.schema.yml"),
            ],
        ),
        ops: vec![
            op(
                OpKind::Move,
                "users",
                "archive/users.schema.yml",
                Some("users.schema.yml"),
                "users: 1\n",
            ),
            op(
                OpKind::Upsert,
                "fresh",
                "users.schema.yml",
                None,
                "fresh: 1\n",
            ),
        ],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    save_project(&config_path, replaced).unwrap();
    assert_eq!(read("archive/users.schema.yml"), tagged("users: 1"));
    assert_eq!(read("users.schema.yml"), tagged("fresh: 1"));

    // A move's source must be the index's own file on disk.
    let project = api::load_project(&config_path).unwrap();
    refused(&dir, || SaveRequest {
        config: config_with(&project.config, &[("orders", "sales.schema.yml")]),
        ops: vec![op(
            OpKind::Move,
            "orders",
            "sales.schema.yml",
            Some("./orders.schema.yml"),
            "orders: 2\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });

    std::fs::remove_dir_all(&dir).ok();
}

/// A move onto a file that already exists says so in the review, however the
/// destination is spelled; a write reads the file it replaces on the same
/// normalized path.
#[test]
fn a_move_onto_an_existing_file_is_flagged() {
    let dir = own_fixture("overwrite");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    std::fs::write(dir.join("old.schema.yml"), "old: 1\n").unwrap();
    for path in ["old.schema.yml", "./old.schema.yml", "x/../old.schema.yml"] {
        let request = SaveRequest {
            config: config_with(&project.config, &[("orders", path)]),
            ops: vec![op(
                OpKind::Move,
                "orders",
                path,
                Some("orders.schema.yml"),
                "orders: 1\n",
            )],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        };
        let diffs = diff_project(&config_path, request).unwrap();
        let moved = diffs.last().unwrap();
        assert_eq!(moved.op, api::DiffOp::Move);
        assert_eq!(moved.warning.as_deref(), Some("overwrites"), "{path}");
        assert!(moved.path.ends_with("/old.schema.yml") && !moved.path.contains(".."));
    }

    let orders = std::fs::read_to_string(dir.join("orders.schema.yml")).unwrap();
    let request = SaveRequest {
        config: config_with(&project.config, &[("orders", "x/../orders.schema.yml")]),
        ops: vec![op(
            OpKind::Upsert,
            "orders",
            "x/../orders.schema.yml",
            None,
            "orders: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    let diffs = diff_project(&config_path, request).unwrap();
    assert_eq!(diffs.last().unwrap().current, orders);

    std::fs::remove_dir_all(&dir).ok();
}

/// An `op` for a renamed index, `was` its name on disk.
fn renamed(kind: OpKind, was: &str, index: &str, path: &str, from: Option<&str>) -> FileOp {
    op(kind, index, path, from, &format!("{was}: renamed\n"))
}

/// The config identity the client sends: the names on disk, and for each
/// saved index its position among them.
fn identity(on_disk: &ConfigToml, after: &[Option<usize>]) -> Option<ConfigIdentity> {
    Some(ConfigIdentity {
        before: on_disk.index.iter().map(|e| e.name.to_string()).collect(),
        after: after.to_vec(),
        sinks: None,
    })
}

/// `config` with the index `name` removed.
fn config_without(config: &ConfigToml, name: &str) -> ConfigToml {
    let mut config = config.clone();
    config.index.retain(|e| e.name.as_str() != name);
    config
}

/// `config` with the index `from` renamed to `to` (its schema path kept).
fn config_renamed(config: &ConfigToml, from: &str, to: &str) -> ConfigToml {
    let mut value = serde_json::to_value(config).unwrap();
    for entry in value["index"].as_array_mut().unwrap() {
        if entry["name"] == from {
            entry["name"] = to.into();
        }
    }
    serde_json::from_value(value).unwrap()
}

/// The config file's path as the review reports it (resolved on disk).
fn config_shown(dir: &Path) -> String {
    std::fs::canonicalize(dir.join("flusso.toml"))
        .unwrap()
        .display()
        .to_string()
}

/// `request` is reviewed (with every file checked), but refused by the save
/// with its unchecked files, which writes nothing.
fn save_refused(dir: &Path, request: impl Fn() -> SaveRequest) {
    let config_path = dir.join("flusso.toml");
    let before = files(dir);
    let review = SaveRequest {
        skip: Vec::new(),
        ..request()
    };
    diff_project(&config_path, review).unwrap();
    assert!(save_project(&config_path, request()).is_err());
    assert_eq!(files(dir), before);
}

/// Leaving `flusso.toml` out of a save (unchecked in the review) checks the
/// ops against the config on disk, which a rename doesn't fit: removing
/// `orders` and renaming `users` to `orders` must not put the users schema in
/// `orders.schema.yml`, and a plain rename must not move `users.schema.yml`
/// away from the config that still names it (issue #270).
#[test]
fn a_rename_is_refused_when_the_config_is_left_out() {
    let dir = own_fixture("skip-config");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    let skip = vec![config_shown(&dir)];

    let taken_over = config_renamed(
        &config_with(
            &config_without(&project.config, "orders"),
            &[("users", "orders.schema.yml")],
        ),
        "users",
        "orders",
    );
    for kind in [OpKind::Move, OpKind::Upsert] {
        save_refused(&dir, || SaveRequest {
            config: taken_over.clone(),
            ops: vec![renamed(
                kind,
                "users",
                "orders",
                "orders.schema.yml",
                Some("users.schema.yml"),
            )],
            skip: skip.clone(),
            identity: identity(&project.config, &[Some(0), Some(1)]),
            digests: seen(),
        });
    }

    let people = config_renamed(
        &config_with(&project.config, &[("users", "people.schema.yml")]),
        "users",
        "people",
    );
    save_refused(&dir, || SaveRequest {
        config: people.clone(),
        ops: vec![renamed(
            OpKind::Move,
            "users",
            "people",
            "people.schema.yml",
            Some("users.schema.yml"),
        )],
        skip: skip.clone(),
        identity: identity(&project.config, &[Some(0), Some(1), Some(2)]),
        digests: seen(),
    });
    assert!(dir.join("users.schema.yml").is_file());
    assert!(!dir.join("people.schema.yml").exists());

    std::fs::remove_dir_all(&dir).ok();
}

/// The other way round: a written config may not name a file the save leaves
/// out, so every index of the config on disk keeps its file.
#[test]
fn the_config_is_refused_when_a_file_it_needs_is_left_out() {
    let dir = own_fixture("skip-op");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    let people = config_renamed(
        &config_with(&project.config, &[("users", "people.schema.yml")]),
        "users",
        "people",
    );
    let request = |skip: Vec<String>| SaveRequest {
        config: people.clone(),
        ops: vec![renamed(
            OpKind::Move,
            "users",
            "people",
            "people.schema.yml",
            Some("users.schema.yml"),
        )],
        skip,
        identity: identity(&project.config, &[Some(0), Some(1), Some(2)]),
        digests: seen(),
    };
    let diffs = diff_project(&dir.join("flusso.toml"), request(Vec::new())).unwrap();
    let moved = diffs.last().unwrap();
    assert!(moved.needs_config);
    let moved = moved.path.clone();
    save_refused(&dir, || request(vec![moved.clone()]));

    let fresh = config_with(&project.config, &[("fresh", "fresh.schema.yml")]);
    refused(&dir, || SaveRequest {
        config: fresh.clone(),
        ops: Vec::new(),
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });
    std::fs::remove_dir_all(&dir).ok();
}

/// What doesn't depend on the new config is saved without it: an edit of an
/// index on its own file, with `flusso.toml` left out.
#[test]
fn an_edit_is_saved_with_the_config_left_out() {
    let dir = own_fixture("skip-edit");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let config_text = std::fs::read_to_string(&config_path).unwrap();
    let people = config_renamed(&project.config, "users", "people");
    let request = SaveRequest {
        config: people,
        ops: vec![op(
            OpKind::Upsert,
            "orders",
            "orders.schema.yml",
            None,
            "orders: 1\n",
        )],
        skip: vec![config_shown(&dir)],
        identity: None,
        digests: seen(),
    };
    let diffs = diff_project(&config_path, request).unwrap();
    assert!(!diffs.last().unwrap().needs_config);
    let request = SaveRequest {
        config: config_renamed(&project.config, "users", "people"),
        ops: vec![op(
            OpKind::Upsert,
            "orders",
            "orders.schema.yml",
            None,
            "orders: 1\n",
        )],
        skip: vec![config_shown(&dir)],
        identity: None,
        digests: seen(),
    };
    save_project(&config_path, request).unwrap();
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), config_text);
    assert_eq!(
        std::fs::read_to_string(dir.join("orders.schema.yml")).unwrap(),
        tagged("orders: 1")
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Paths are compared as the filesystem resolves them: through `sub -> .`,
/// `sub/orders.schema.yml` is orders' file and `sub/flusso.toml` the config.
#[cfg(unix)]
#[test]
fn a_symlink_cannot_reach_another_index_s_file_or_the_config() {
    let dir = own_fixture("symlink");
    std::os::unix::fs::symlink(".", dir.join("sub")).unwrap();
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    for path in [
        "sub/orders.schema.yml",
        "sub/flusso.toml",
        "sub/sub/flusso.toml",
    ] {
        for kind in [OpKind::Upsert, OpKind::Move] {
            refused(&dir, || SaveRequest {
                config: config_with(&project.config, &[("users", path)]),
                ops: vec![op(
                    kind,
                    "users",
                    path,
                    Some("users.schema.yml"),
                    "users: 1\n",
                )],
                skip: Vec::new(),
                identity: None,
                digests: seen(),
            });
        }
    }
    refused(&dir, || SaveRequest {
        config: config_with(&project.config, &[("users", "people.schema.yml")]),
        ops: vec![op(
            OpKind::Move,
            "users",
            "people.schema.yml",
            Some("sub/flusso.toml"),
            "users: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });

    let orders = std::fs::read_to_string(dir.join("orders.schema.yml")).unwrap();
    let from_orders = || SaveRequest {
        config: config_with(&project.config, &[("users", "people.schema.yml")]),
        ops: vec![op(
            OpKind::Move,
            "users",
            "people.schema.yml",
            Some("sub/orders.schema.yml"),
            "users: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    refused(&dir, from_orders);
    assert_eq!(
        std::fs::read_to_string(dir.join("orders.schema.yml")).unwrap(),
        orders
    );
    assert!(dir.join("users.schema.yml").is_file());

    std::fs::remove_dir_all(&dir).ok();
}

/// A project opened through a symlinked directory: the config's real path and
/// a `..` back through the link both reach the same files.
#[cfg(unix)]
#[test]
fn a_project_opened_through_a_symlink_resolves_its_paths() {
    let dir = own_fixture("linked");
    let link = dir.with_file_name(format!(
        "{}-link",
        dir.file_name().unwrap().to_string_lossy()
    ));
    std::fs::remove_file(&link).ok();
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let config_path = link.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let real_config = config_shown(&dir);
    let up = format!(
        "../{}/orders.schema.yml",
        dir.file_name().unwrap().to_string_lossy()
    );
    for path in [real_config.as_str(), up.as_str()] {
        let before = files(&dir);
        let request = || SaveRequest {
            config: config_with(&project.config, &[("users", path)]),
            ops: vec![op(OpKind::Upsert, "users", path, None, "users: 1\n")],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        };
        assert!(diff_project(&config_path, request()).is_err(), "{path}");
        assert!(save_project(&config_path, request()).is_err(), "{path}");
        assert_eq!(files(&dir), before);
    }
    std::fs::remove_file(&link).ok();
    std::fs::remove_dir_all(&dir).ok();
}

/// On a case-insensitive filesystem `Orders.schema.yml` is orders' file and
/// `FLUSSO.TOML` the config: a path differing only in case is refused
/// everywhere.
#[test]
fn a_path_differing_only_in_case_is_refused() {
    let dir = own_fixture("case");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    for path in ["Orders.schema.yml", "FLUSSO.TOML", "x/../Flusso.toml"] {
        for kind in [OpKind::Upsert, OpKind::Move] {
            refused(&dir, || SaveRequest {
                config: config_with(&project.config, &[("users", path)]),
                ops: vec![op(
                    kind,
                    "users",
                    path,
                    Some("users.schema.yml"),
                    "users: 1\n",
                )],
                skip: Vec::new(),
                identity: None,
                digests: seen(),
            });
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A schema path that is a folder is refused before anything is written: no
/// config rewrite, no temp file.
#[test]
fn a_folder_as_a_schema_path_changes_nothing() {
    let dir = own_fixture("folder");
    std::fs::create_dir_all(dir.join("people.schema.yml")).unwrap();
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    for kind in [OpKind::Upsert, OpKind::Move] {
        refused(&dir, || SaveRequest {
            config: config_with(&project.config, &[("users", "people.schema.yml")]),
            ops: vec![op(
                kind,
                "users",
                "people.schema.yml",
                Some("users.schema.yml"),
                "users: 1\n",
            )],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        });
    }
    assert_eq!(
        std::fs::read_dir(dir.join("people.schema.yml"))
            .unwrap()
            .count(),
        0
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A write that fails while staging leaves every file as it was and no temp
/// file or created folder behind.
#[cfg(unix)]
#[test]
fn a_failed_write_leaves_no_temp_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = own_fixture("readonly");
    let locked = dir.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(locked.join("probe"), "").is_ok() {
        // Running as root: permissions don't stop the write.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        return;
    }
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    let before = files(&dir);
    let request = SaveRequest {
        config: config_with(
            &project.config,
            &[
                ("users", "fresh/users.schema.yml"),
                ("orders", "locked/orders.schema.yml"),
            ],
        ),
        ops: vec![
            op(
                OpKind::Move,
                "users",
                "fresh/users.schema.yml",
                Some("users.schema.yml"),
                "users: 1\n",
            ),
            op(
                OpKind::Move,
                "orders",
                "locked/orders.schema.yml",
                Some("orders.schema.yml"),
                "orders: 1\n",
            ),
        ],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    assert!(save_project(&dir.join("flusso.toml"), request).is_err());
    assert_eq!(files(&dir), before);
    assert!(!dir.join("fresh").exists());
    assert_eq!(std::fs::read_dir(&locked).unwrap().count(), 0);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

/// A move takes only the same index's file on disk as its source: one from
/// any other file in the project (`flusso.lock`, a removed index's file, as a
/// forged request could send) is refused, and the file stays.
#[test]
fn a_move_from_a_file_that_is_not_the_index_s_is_refused() {
    let dir = own_fixture("not-own");
    let config_path = dir.join("flusso.toml");
    std::fs::write(dir.join("flusso.lock"), "lock\n").unwrap();
    let project = api::load_project(&config_path).unwrap();
    for from in ["flusso.lock", "products.schema.yml"] {
        let config = config_without(&project.config, "products");
        let request = || SaveRequest {
            config: config.clone(),
            ops: vec![op(
                OpKind::Move,
                "users",
                "users.schema.yml",
                Some(from),
                "users: 1\n",
            )],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        };
        refused(&dir, request);
        assert!(dir.join(from).is_file(), "{from}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A schema path with a trailing slash or `./` is saved as flusso opens it.
#[test]
fn a_schema_path_is_saved_normalized() {
    let dir = own_fixture("trailing");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let schema = project
        .indexes
        .iter()
        .find(|i| i.name == "users")
        .unwrap()
        .schema
        .clone();
    let request = SaveRequest {
        config: config_with(&project.config, &[("users", "./people.schema.yml/")]),
        ops: vec![FileOp {
            schema,
            base: None,
            ..op(
                OpKind::Move,
                "users",
                "people.schema.yml/",
                Some("users.schema.yml"),
                "",
            )
        }],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    };
    save_project(&config_path, request).unwrap();
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("schema = \"people.schema.yml\""), "{text}");
    let reopened = api::load_project(&config_path).unwrap();
    let users = reopened.indexes.iter().find(|i| i.name == "users").unwrap();
    assert!(users.schema.is_some(), "{:?}", users.error);
    assert!(!dir.join("users.schema.yml").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// The ids the client sends for `fields`: the uid of each field is its path
/// of old names, so `renamed` (new, old) keeps a renamed field's id.
fn ids(fields: &[kernel::Field], parent: &str, renamed: &[(&str, &str)]) -> serde_json::Value {
    fields
        .iter()
        .map(|field| {
            let name = field.field.as_ref();
            let was = renamed
                .iter()
                .find(|(new, _)| *new == name)
                .map_or(name, |(_, old)| *old);
            let uid = format!("{parent}/{was}");
            let children: &[kernel::Field] = match &field.source {
                kernel::FieldSource::Group(fields) => fields,
                kernel::FieldSource::Relation(kernel::Relation::Join(join)) => &join.fields,
                _ => &[],
            };
            serde_json::json!({ "name": name, "uid": uid, "fields": ids(children, &uid, renamed) })
        })
        .collect()
}

#[test]
fn a_diff_pairs_by_the_ids_it_is_sent_and_reports_dropped_comments() {
    let dir = fixture();
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let users = project.indexes.iter().find(|i| i.name == "users").unwrap();
    let before = users.schema.clone().unwrap();
    let mut after = before.clone();
    after.fields.retain(|f| f.field.as_ref() != "orders");
    let count = after
        .fields
        .iter_mut()
        .find(|f| f.field.as_ref() == "orderCount")
        .unwrap();
    count.field = kernel::FieldName::try_new("ordersTotal").unwrap();
    let mut config = serde_json::to_value(&project.config).unwrap();
    let index = config["index"].as_array_mut().unwrap();
    index.remove(2);
    index[1]["name"] = "goods".into();

    let request = |identity: bool| -> SaveRequest {
        let mut op = serde_json::json!({
            "kind": "upsert",
            "index": "users",
            "path": "users.schema.yml",
            "schema": after,
        });
        let mut body = serde_json::json!({
            "digests": seen(),
            "config": config,
            "ops": [],
            "identity": { "before": ["users", "products", "orders"], "after": [0, 1] },
        });
        if identity {
            op["identity"] = serde_json::json!({
                "before": ids(&before.fields, "", &[]),
                "after": ids(&after.fields, "", &[("ordersTotal", "orderCount")]),
            });
        }
        body["ops"] = serde_json::json!([op]);
        serde_json::from_value(body).unwrap()
    };

    let diffs = diff_project(&config_path, request(true)).unwrap();
    let toml = serde_json::to_value(&diffs[0]).unwrap();
    assert!(toml.get("dropped").is_none(), "{toml}");
    let next = toml["next"].as_str().unwrap();
    assert!(
        next.contains("name = \"goods\"\nschema = \"products.schema.yml\""),
        "{next}"
    );
    assert!(!next.contains("name = \"orders\""));
    let yaml = serde_json::to_value(&diffs[1]).unwrap();
    assert!(yaml.get("dropped").is_none(), "{yaml}");
    let next = yaml["next"].as_str().unwrap();
    assert!(
        next.contains("  # Aggregates over the user's orders.\n  - count: ordersTotal\n"),
        "{next}"
    );
    assert!(!next.contains("One-to-many: orders"), "{next}");

    // Without ids the renamed count is a new field, and either removed field
    // may be the one it was: their comments (4 on `orders`, 1 on the count)
    // are dropped, and the review says so.
    let diffs = diff_project(&config_path, request(false)).unwrap();
    let yaml = serde_json::to_value(&diffs[1]).unwrap();
    assert_eq!(yaml["dropped"], 5, "{yaml}");
    assert!(!yaml["next"].as_str().unwrap().contains("# Aggregates over"));
}

/// Leaving `flusso.toml` out, with the files linked to it (a renamed, moved
/// or new index), still saves an unrelated schema edit: the ops left out are
/// not written, so they are not checked against the config on disk (#270).
#[test]
fn the_config_and_its_linked_files_can_be_left_out_of_a_save() {
    let dir = own_fixture("skip-linked");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let all = identity(&project.config, &[Some(0), Some(1), Some(2)]);
    let edit = op(
        OpKind::Upsert,
        "orders",
        "orders.schema.yml",
        None,
        "orders: edited\n",
    );
    let cases: Vec<(ConfigToml, FileOp, Option<ConfigIdentity>)> = vec![
        (
            config_renamed(
                &config_with(&project.config, &[("users", "people.schema.yml")]),
                "users",
                "people",
            ),
            renamed(
                OpKind::Move,
                "users",
                "people",
                "people.schema.yml",
                Some("users.schema.yml"),
            ),
            all.clone(),
        ),
        (
            config_with(&project.config, &[("users", "sub/users.schema.yml")]),
            op(
                OpKind::Move,
                "users",
                "sub/users.schema.yml",
                Some("users.schema.yml"),
                "users: moved\n",
            ),
            all.clone(),
        ),
        (
            config_with(&project.config, &[("fresh", "fresh.schema.yml")]),
            op(
                OpKind::Upsert,
                "fresh",
                "fresh.schema.yml",
                None,
                "fresh: 1\n",
            ),
            identity(&project.config, &[Some(0), Some(1), Some(2), None]),
        ),
    ];
    let before = files(&dir);
    for (config, linked, identity) in cases {
        let request = |skip: Vec<String>| SaveRequest {
            config: config.clone(),
            ops: vec![linked.clone(), edit.clone()],
            skip,
            identity: identity.clone(),
            digests: seen(),
        };
        let diffs = diff_project(&config_path, request(Vec::new())).unwrap();
        let linked_path = diffs.get(1).unwrap();
        assert!(linked_path.needs_config);
        let skip = vec![config_shown(&dir), linked_path.path.clone()];
        let saved = save_project(&config_path, request(skip)).unwrap();
        assert_eq!(saved.written.len(), 1, "{:?}", saved.written);
        let mut expected = before.clone();
        expected.insert("orders.schema.yml".into(), tagged("orders: edited"));
        assert_eq!(files(&dir), expected);
        assert!(!dir.join("sub").exists());
        std::fs::write(dir.join("orders.schema.yml"), &before["orders.schema.yml"]).unwrap();
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The server works out which index on disk each saved index is (from the
/// config identity, else by name) and never takes the request's word for it:
/// with `orders` removed and `users` renamed to `orders`, the new `orders`
/// is `users`, so its schema can't go into `orders.schema.yml` while the
/// config on disk still names the old `orders` there.
#[test]
fn which_index_an_op_is_comes_from_the_config_identity() {
    let dir = own_fixture("derived");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    let taken_over = config_renamed(
        &config_with(
            &config_without(&project.config, "orders"),
            &[("users", "orders.schema.yml")],
        ),
        "users",
        "orders",
    );
    let users_is_orders = identity(&project.config, &[Some(0), Some(1)]);
    let upsert = || {
        op(
            OpKind::Upsert,
            "orders",
            "orders.schema.yml",
            None,
            "users: schema\n",
        )
    };
    // The config left out: the op only fits the new config.
    save_refused(&dir, || SaveRequest {
        config: taken_over.clone(),
        ops: vec![upsert()],
        skip: vec![config_shown(&dir)],
        identity: users_is_orders.clone(),
        digests: seen(),
    });
    // The config written without the op: `orders.schema.yml` holds the old
    // `orders`, which is not the new `orders`.
    refused(&dir, || SaveRequest {
        config: taken_over.clone(),
        ops: Vec::new(),
        skip: Vec::new(),
        identity: users_is_orders.clone(),
        digests: seen(),
    });
    // A move must start at the index's own file on disk.
    refused(&dir, || SaveRequest {
        config: taken_over.clone(),
        ops: vec![op(
            OpKind::Move,
            "orders",
            "orders.schema.yml",
            Some("products.schema.yml"),
            "users: schema\n",
        )],
        skip: Vec::new(),
        identity: users_is_orders.clone(),
        digests: seen(),
    });
    // The request can't name the index it was: an unknown field is refused.
    let forged = serde_json::json!({
        "digests": seen(),
        "config": config_without(&project.config, "products"),
        "ops": [{
            "kind": "move", "index": "users", "was": "products",
            "from": "products.schema.yml", "path": "users.schema.yml",
            "schema": schema_of(&tagged("x: 1")), "base": tagged("x: 1"),
        }],
    });
    let error = serde_json::from_value::<SaveRequest>(forged).unwrap_err();
    assert!(error.to_string().contains("unknown field `was`"), "{error}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A written config can't point an index at a file that holds another
/// index's schema, unless the save writes it for both; two indexes may keep
/// sharing a file only when they already did.
#[test]
fn a_config_cannot_repoint_an_index_at_another_index_s_file() {
    let dir = own_fixture("repoint");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    refused(&dir, || SaveRequest {
        config: config_with(&project.config, &[("users", "orders.schema.yml")]),
        ops: Vec::new(),
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });
    refused(&dir, || SaveRequest {
        config: config_with(&project.config, &[("users", "orders.schema.yml")]),
        ops: vec![op(
            OpKind::Upsert,
            "users",
            "orders.schema.yml",
            None,
            "users: 1\n",
        )],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });

    // Two indexes already sharing a file keep it without writing it.
    let shared = config_with(&project.config, &[("copy", "users.schema.yml")]);
    save_project(
        &config_path,
        SaveRequest {
            config: shared.clone(),
            ops: vec![
                op(OpKind::Upsert, "users", "users.schema.yml", None, "u: 1\n"),
                op(OpKind::Upsert, "copy", "users.schema.yml", None, "u: 1\n"),
            ],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        },
    )
    .unwrap();
    let mut toggled = serde_json::to_value(&shared).unwrap();
    toggled["index"][3]["enabled"] = false.into();
    save_project(
        &config_path,
        SaveRequest {
            config: serde_json::from_value(toggled).unwrap(),
            ops: Vec::new(),
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        },
    )
    .unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

/// A `skip` path is resolved like every other path: the config left out
/// through the symlinked project path is left out.
#[cfg(unix)]
#[test]
fn a_skip_path_through_a_symlink_is_skipped() {
    let dir = own_fixture("skip-link");
    let link = dir.with_file_name(format!(
        "{}-link",
        dir.file_name().unwrap().to_string_lossy()
    ));
    std::fs::remove_file(&link).ok();
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let config_path = link.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let config_text = std::fs::read_to_string(dir.join("flusso.toml")).unwrap();
    let people = config_renamed(
        &config_with(&project.config, &[("users", "people.schema.yml")]),
        "users",
        "people",
    );
    let skip = vec![link.join("flusso.toml").display().to_string()];
    save_refused(&dir, || SaveRequest {
        config: people.clone(),
        ops: vec![renamed(
            OpKind::Move,
            "users",
            "people",
            "people.schema.yml",
            Some("users.schema.yml"),
        )],
        skip: skip.clone(),
        identity: identity(&project.config, &[Some(0), Some(1), Some(2)]),
        digests: seen(),
    });
    save_project(
        &config_path,
        SaveRequest {
            config: people.clone(),
            ops: vec![op(
                OpKind::Upsert,
                "orders",
                "orders.schema.yml",
                None,
                "orders: 1\n",
            )],
            skip,
            identity: identity(&project.config, &[Some(0), Some(1), Some(2)]),
            digests: seen(),
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("flusso.toml")).unwrap(),
        config_text
    );
    std::fs::remove_file(&link).ok();
    std::fs::remove_dir_all(&dir).ok();
}

/// An index added with no schema file can't be saved, and the refusal names
/// the file relative to the project.
#[test]
fn an_added_index_needs_its_schema_file() {
    let dir = own_fixture("no-schema");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let request = || SaveRequest {
        config: config_with(&project.config, &[("new_index", "new_index.schema.yml")]),
        ops: Vec::new(),
        skip: Vec::new(),
        identity: identity(&project.config, &[Some(0), Some(1), Some(2), None]),
        digests: seen(),
    };
    refused(&dir, request);
    let err = diff_project(&config_path, request())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`new_index` has no schema file: new_index.schema.yml does not exist"),
        "{err}"
    );
    assert!(!err.contains(&*dir.to_string_lossy()), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A new index may take a file no index used only when that file reads as a
/// schema: anything else would leave a project that does not load.
#[test]
fn a_new_index_cannot_take_a_file_that_is_not_a_schema() {
    let dir = own_fixture("not-a-schema");
    let config_path = dir.join("flusso.toml");
    std::fs::write(dir.join("notes.txt"), "not a schema\n").unwrap();
    let project = api::load_project(&config_path).unwrap();
    let request = || SaveRequest {
        config: config_with(&project.config, &[("extra", "notes.txt")]),
        ops: Vec::new(),
        skip: Vec::new(),
        identity: identity(&project.config, &[Some(0), Some(1), Some(2), None]),
        digests: seen(),
    };
    refused(&dir, request);
    let err = format!("{:#}", diff_project(&config_path, request()).unwrap_err());
    assert!(err.contains("does not read as a schema"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Removing an index and adding one with its name writes the new schema over
/// the old file in the designer's own form, and the review flags that it
/// replaces an existing file.
#[test]
fn a_new_index_over_a_removed_one_s_file_is_flagged() {
    let dir = own_fixture("readd");
    let config_path = dir.join("flusso.toml");
    let project = api::load_project(&config_path).unwrap();
    let request = SaveRequest {
        config: project.config.clone(),
        ops: vec![op(
            OpKind::Upsert,
            "orders",
            "orders.schema.yml",
            None,
            "orders: new\n",
        )],
        skip: Vec::new(),
        identity: identity(&project.config, &[Some(0), Some(1), None]),
        digests: seen(),
    };
    let diffs = diff_project(&config_path, request).unwrap();
    let written = diffs.last().unwrap();
    assert_eq!(written.warning.as_deref(), Some("overwrites"));
    assert!(written.needs_config);

    // The old file lends the new index none of its comments.
    let orders = project
        .indexes
        .iter()
        .find(|i| i.name == "orders")
        .unwrap()
        .schema
        .clone();
    let readd = SaveRequest {
        config: project.config.clone(),
        ops: vec![FileOp {
            schema: orders,
            base: None,
            ..op(OpKind::Upsert, "orders", "orders.schema.yml", None, "")
        }],
        skip: Vec::new(),
        identity: identity(&project.config, &[Some(0), Some(1), None]),
        digests: seen(),
    };
    let diffs = diff_project(&config_path, readd).unwrap();
    let written = diffs.last().unwrap();
    assert!(written.current.contains('#'));
    assert!(!written.next.contains('#'), "{}", written.next);

    let edit = SaveRequest {
        config: project.config.clone(),
        ops: vec![op(
            OpKind::Upsert,
            "orders",
            "orders.schema.yml",
            None,
            "orders: edit\n",
        )],
        skip: Vec::new(),
        identity: identity(&project.config, &[Some(0), Some(1), Some(2)]),
        digests: seen(),
    };
    let diffs = diff_project(&config_path, edit).unwrap();
    assert_eq!(diffs.last().unwrap().warning, None);
    std::fs::remove_dir_all(&dir).ok();
}

/// A `*.schema.yml` with CRLF line endings keeps them, and its comments,
/// through a field rename and through a value edit, with no notice (the
/// field ids the designer sends say which field was renamed).
#[test]
fn a_crlf_schema_keeps_its_line_endings_and_comments() {
    let dir = own_fixture("crlf");
    let config_path = dir.join("flusso.toml");
    let lf = std::fs::read_to_string(dir.join("users.schema.yml")).unwrap();
    std::fs::write(dir.join("users.schema.yml"), lf.replace('\n', "\r\n")).unwrap();
    let project = api::load_project(&config_path).unwrap();
    let schema = project
        .indexes
        .iter()
        .find(|i| i.name == "users")
        .unwrap()
        .schema
        .clone()
        .unwrap();
    let mut rename = schema.clone();
    let field = rename
        .fields
        .iter_mut()
        .find(|f| f.field.as_ref() == "fullName")
        .unwrap();
    field.field = kernel::FieldName::try_new("displayName").unwrap();
    let mut value = schema.clone();
    value.primary_key = None;
    for (label, edited, renames) in [
        ("rename", rename, &[("displayName", "fullName")][..]),
        ("value", value, &[][..]),
    ] {
        let ids = serde_json::json!({
            "before": ids(&schema.fields, "", &[]),
            "after": ids(&edited.fields, "", renames),
        });
        let request = SaveRequest {
            config: project.config.clone(),
            ops: vec![FileOp {
                schema: Some(edited),
                identity: Some(serde_json::from_value(ids).unwrap()),
                base: None,
                ..op(OpKind::Upsert, "users", "users.schema.yml", None, "")
            }],
            skip: Vec::new(),
            identity: None,
            digests: seen(),
        };
        let diffs = diff_project(&config_path, request).unwrap();
        let written = diffs.last().unwrap();
        assert!(written.changed, "{label}");
        assert_eq!(written.notice, None, "{label}");
        assert_eq!(written.dropped, 0, "{label}");
        assert!(
            !written.next.replace("\r\n", "").contains('\n'),
            "{label}: a bare LF"
        );
        assert_eq!(
            written.next.matches('#').count(),
            lf.matches('#').count(),
            "{label}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A request's digests standing for a page that has seen the project as it
/// is when the request is sent: filled in by [`save_project`],
/// [`diff_project`] and [`review_project`].
fn seen() -> api::Digests {
    BTreeMap::from([(SEEN.to_owned(), None)])
}

const SEEN: &str = "\0seen";

/// Every file under `dir` (and the files the project names), by its path
/// relative to `dir`, with its digest; a schema file the config names that
/// is missing as `None`.
fn on_disk(config_path: &Path) -> api::Digests {
    fn walk(root: &Path, dir: &Path, out: &mut api::Digests) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                let key = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(key, Some(sha256(&bytes)));
            }
        }
    }
    let dir = config_path.parent().unwrap();
    let mut out = api::load_project(config_path)
        .map(|p| p.digests)
        .unwrap_or_default();
    walk(dir, dir, &mut out);
    out
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn filled(config_path: &Path, mut request: SaveRequest) -> SaveRequest {
    if request.digests.contains_key(SEEN) {
        request.digests = on_disk(config_path);
    }
    request
}

fn save_project(config_path: &Path, request: SaveRequest) -> anyhow::Result<api::SaveResponse> {
    api::save_project(config_path, filled(config_path, request))
}

fn diff_project(config_path: &Path, request: SaveRequest) -> anyhow::Result<Vec<api::OpDiff>> {
    api::diff_project(config_path, filled(config_path, request))
}

fn review_project(config_path: &Path, request: SaveRequest) -> anyhow::Result<api::Review> {
    api::review_project(config_path, filled(config_path, request))
}

/// A page: what it loaded of the project, and the digests it holds.
struct Page {
    config_path: PathBuf,
    project: api::Project,
    digests: api::Digests,
}

impl Page {
    fn open(dir: &Path) -> Self {
        let config_path = dir.join("flusso.toml");
        let project = api::load_project(&config_path).unwrap();
        let digests = project.digests.clone();
        Self {
            config_path,
            project,
            digests,
        }
    }

    fn request(&self, config: ConfigToml, ops: Vec<FileOp>, skip: Vec<String>) -> SaveRequest {
        SaveRequest {
            config,
            ops,
            skip,
            identity: None,
            digests: self.digests.clone(),
        }
    }

    /// The loaded config with sink `sink`'s `key` set to `value`.
    fn sink_set(&self, sink: &str, key: &str, value: serde_json::Value) -> ConfigToml {
        let mut config = serde_json::to_value(&self.project.config).unwrap();
        config["sinks"][sink][key] = value;
        serde_json::from_value(config).unwrap()
    }

    /// Save, and hold the digests the save returned, as the page does.
    fn save(&mut self, request: SaveRequest) -> anyhow::Result<api::SaveResponse> {
        let saved = save_project(&self.config_path, request)?;
        self.digests.extend(saved.digests.clone());
        Ok(saved)
    }

    /// A save of `request` refused as stale, and the project left as it was:
    /// the refused files, project-relative, with what happened to each.
    fn refused(&mut self, request: SaveRequest) -> Vec<(String, api::StaleChange)> {
        let dir = self.config_path.parent().unwrap().to_path_buf();
        let before = files(&dir);
        let err = self.save(request).unwrap_err();
        let stale = err
            .downcast_ref::<api::Stale>()
            .unwrap_or_else(|| panic!("not refused as stale: {err:#}"));
        assert!(err.to_string().contains("Reload the page"), "{err}");
        assert_eq!(files(&dir), before, "a refused save wrote");
        stale
            .files
            .iter()
            .map(|f| (f.path.clone(), f.change))
            .collect()
    }
}

fn changed(path: &str) -> Vec<(String, api::StaleChange)> {
    vec![(path.to_owned(), api::StaleChange::Changed)]
}

/// Issue #280: two pages load the project and each edits a sink. The first
/// save goes through; the second is refused, naming flusso.toml, and leaves
/// the first one's edit (and the file's comments) in place. Its review shows
/// the file as changed, with the digest that would overwrite it anyway.
#[test]
fn a_page_cannot_save_over_a_file_another_page_saved() {
    let dir = own_fixture("pages");
    let mut a = Page::open(&dir);
    let mut b = Page::open(&dir);

    let edit = a.sink_set("primary", "url", "http://a:9200".into());
    a.save(a.request(edit, Vec::new(), Vec::new())).unwrap();
    let after_a = std::fs::read_to_string(dir.join("flusso.toml")).unwrap();
    assert!(after_a.contains("http://a:9200") && after_a.contains("# Index defaults"));

    let edit = b.sink_set("audit", "pretty", false.into());
    assert_eq!(
        b.refused(b.request(edit.clone(), Vec::new(), Vec::new())),
        changed("flusso.toml")
    );
    let review = review_project(&b.config_path, b.request(edit, Vec::new(), Vec::new()))
        .unwrap()
        .diffs;
    assert_eq!(review[0].current, after_a, "the review is against the disk");
    let stale = &review[0].stale[0];
    assert_eq!(stale.change, api::StaleChange::Changed);
    assert_eq!(
        stale.on_disk.as_deref(),
        api::load_project(&b.config_path).unwrap().digests["flusso.toml"].as_deref()
    );

    // B reloads, makes its edit again, and saves: both edits are kept.
    let mut b = Page::open(&dir);
    let edit = b.sink_set("audit", "pretty", false.into());
    b.save(b.request(edit, Vec::new(), Vec::new())).unwrap();
    let text = std::fs::read_to_string(dir.join("flusso.toml")).unwrap();
    assert!(
        text.contains("http://a:9200") && text.contains("pretty = false"),
        "{text}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A file the save does not write may change freely: page B saves orders
/// after page A saved users.
#[test]
fn a_page_saves_a_file_another_page_did_not_touch() {
    let dir = own_fixture("other-file");
    let mut a = Page::open(&dir);
    let mut b = Page::open(&dir);
    let users = op(
        OpKind::Upsert,
        "users",
        "users.schema.yml",
        None,
        "users: a\n",
    );
    a.save(a.request(a.project.config.clone(), vec![users], Vec::new()))
        .unwrap();
    let orders = op(
        OpKind::Upsert,
        "orders",
        "orders.schema.yml",
        None,
        "orders: b\n",
    );
    b.save(b.request(b.project.config.clone(), vec![orders], Vec::new()))
        .unwrap();
    let files = files(&dir);
    assert_eq!(files["users.schema.yml"], tagged("users: a"));
    assert_eq!(files["orders.schema.yml"], tagged("orders: b"));
    std::fs::remove_dir_all(&dir).ok();
}

/// An edit made on disk while the page is open (an editor, `git checkout`),
/// a deleted file, and a file whose only change is its line endings or a
/// BOM: each refuses a save of that file, by name. Overwriting anyway takes
/// the review's digest of the file on disk.
#[test]
fn a_file_changed_on_disk_since_the_page_loaded_is_not_overwritten() {
    let dir = own_fixture("on-disk");
    let users = dir.join("users.schema.yml");
    let text = std::fs::read_to_string(&users).unwrap();
    let edit = || {
        op(
            OpKind::Upsert,
            "users",
            "users.schema.yml",
            None,
            "users: 1\n",
        )
    };
    for (label, on_disk) in [
        ("an edit", format!("# edited\n{text}")),
        ("line endings", text.replace('\n', "\r\n")),
        ("a BOM", format!("\u{feff}{text}")),
    ] {
        std::fs::write(&users, &text).unwrap();
        let mut page = Page::open(&dir);
        std::fs::write(&users, &on_disk).unwrap();
        let request =
            |page: &Page| page.request(page.project.config.clone(), vec![edit()], Vec::new());
        assert_eq!(
            page.refused(request(&page)),
            changed("users.schema.yml"),
            "{label}"
        );

        let review = review_project(&page.config_path, request(&page))
            .unwrap()
            .diffs;
        let mut anyway = request(&page);
        let stale = &review[1].stale[0];
        anyway
            .digests
            .insert(stale.path.clone(), stale.on_disk.clone());
        page.save(anyway).unwrap();
        assert_eq!(
            std::fs::read_to_string(&users).unwrap(),
            tagged("users: 1"),
            "{label}"
        );
    }

    let mut page = Page::open(&dir);
    std::fs::remove_file(dir.join("orders.schema.yml")).unwrap();
    let orders = op(
        OpKind::Upsert,
        "orders",
        "orders.schema.yml",
        None,
        "orders: 1\n",
    );
    assert_eq!(
        page.refused(page.request(page.project.config.clone(), vec![orders], Vec::new())),
        [("orders.schema.yml".to_owned(), api::StaleChange::Deleted)]
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A schema file missing when the page loaded that appeared since, and a
/// file the page never loaded that exists where a new index would write:
/// each refuses the save.
#[test]
fn a_file_that_appeared_since_the_page_loaded_is_not_overwritten() {
    let dir = own_fixture("appeared");
    let config_path = dir.join("flusso.toml");
    std::fs::remove_file(dir.join("orders.schema.yml")).unwrap();
    let mut page = Page::open(&dir);
    assert_eq!(page.digests["orders.schema.yml"], None);
    std::fs::write(dir.join("orders.schema.yml"), "theirs: 1\n").unwrap();
    let orders = op(
        OpKind::Upsert,
        "orders",
        "orders.schema.yml",
        None,
        "orders: 1\n",
    );
    assert_eq!(
        page.refused(page.request(page.project.config.clone(), vec![orders], Vec::new())),
        [("orders.schema.yml".to_owned(), api::StaleChange::Created)]
    );

    std::fs::write(dir.join("fresh.schema.yml"), "theirs: 1\n").unwrap();
    let config = config_with(&page.project.config, &[("fresh", "fresh.schema.yml")]);
    let fresh = op(
        OpKind::Upsert,
        "fresh",
        "fresh.schema.yml",
        None,
        "fresh: 1\n",
    );
    let refused = page.refused(page.request(config, vec![fresh], Vec::new()));
    assert!(
        refused.contains(&("fresh.schema.yml".to_owned(), api::StaleChange::Unloaded)),
        "{refused:?}"
    );
    assert!(config_path.exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// Every check of a save reads flusso.toml on disk: a save of a schema file
/// alone is refused while the config is not as the page loaded it, even
/// with the config left out, and the review says so on the config's entry.
#[test]
fn a_schema_save_is_refused_while_the_config_changed_under_it() {
    let dir = own_fixture("config-under");
    let mut page = Page::open(&dir);
    let config = std::fs::read_to_string(dir.join("flusso.toml")).unwrap();
    std::fs::write(dir.join("flusso.toml"), format!("{config}\n# theirs\n")).unwrap();
    let users = || {
        op(
            OpKind::Upsert,
            "users",
            "users.schema.yml",
            None,
            "users: 1\n",
        )
    };
    let skip = vec!["flusso.toml".to_owned()];
    assert_eq!(
        page.refused(page.request(page.project.config.clone(), vec![users()], skip.clone())),
        changed("flusso.toml")
    );
    let review = review_project(
        &page.config_path,
        page.request(page.project.config.clone(), vec![users()], skip),
    )
    .unwrap()
    .diffs;
    assert_eq!(
        review.len(),
        1,
        "nothing planned on a config the page never saw"
    );
    assert_eq!(review[0].stale[0].change, api::StaleChange::Changed);
    std::fs::remove_dir_all(&dir).ok();
}

/// A Code-mode text is the save's base for its file, so it is only as new as
/// the file the page loaded: a newer file on disk refuses it.
#[test]
fn a_code_mode_base_older_than_the_file_is_refused() {
    let dir = own_fixture("code-base");
    let mut page = Page::open(&dir);
    let users = page
        .project
        .indexes
        .iter()
        .find(|i| i.name == "users")
        .unwrap();
    let (schema, base) = (users.schema.clone(), users.raw.clone());
    let text = base.clone().unwrap();
    std::fs::write(dir.join("users.schema.yml"), format!("# theirs\n{text}")).unwrap();
    let mut edited = schema.unwrap();
    edited.primary_key = None;
    let request = page.request(
        page.project.config.clone(),
        vec![FileOp {
            schema: Some(edited),
            base: Some(format!("# mine\n{text}")),
            ..op(OpKind::Upsert, "users", "users.schema.yml", None, "")
        }],
        Vec::new(),
    );
    assert_eq!(page.refused(request), changed("users.schema.yml"));
    std::fs::remove_dir_all(&dir).ok();
}

/// A page that saves holds the digests its save returned: edit, save, edit,
/// save, move, save again, all with no reload.
#[test]
fn a_page_saves_again_after_its_own_save_without_reloading() {
    let dir = own_fixture("own-saves");
    let mut page = Page::open(&dir);
    for n in 1..=3 {
        let edit = page.sink_set("primary", "url", format!("http://{n}:9200").into());
        let users = op(
            OpKind::Upsert,
            "users",
            "users.schema.yml",
            None,
            &format!("users: {n}\n"),
        );
        page.save(page.request(edit, vec![users], Vec::new()))
            .unwrap();
    }
    let config = config_with(&page.project.config, &[("users", "moved.schema.yml")]);
    let moved = op(
        OpKind::Move,
        "users",
        "moved.schema.yml",
        Some("users.schema.yml"),
        "users: 4\n",
    );
    page.save(page.request(config.clone(), vec![moved], Vec::new()))
        .unwrap();
    assert_eq!(page.digests["users.schema.yml"], None);
    let users = op(
        OpKind::Upsert,
        "users",
        "moved.schema.yml",
        None,
        "users: 5\n",
    );
    page.save(page.request(config, vec![users], Vec::new()))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("moved.schema.yml")).unwrap(),
        tagged("users: 5")
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A project folder deleted, or replaced by another copy, while the page is
/// open: the save is refused by name, and a deleted folder is not made again.
#[test]
fn a_project_folder_replaced_or_deleted_refuses_the_save() {
    let dir = own_fixture("replaced");
    let mut page = Page::open(&dir);
    let users = || {
        op(
            OpKind::Upsert,
            "users",
            "users.schema.yml",
            None,
            "users: 1\n",
        )
    };
    let request =
        |page: &Page| page.request(page.project.config.clone(), vec![users()], Vec::new());

    let aside = dir.with_extension("aside");
    std::fs::remove_dir_all(&aside).ok();
    std::fs::rename(&dir, &aside).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files(&aside) {
        std::fs::write(dir.join(&name), text.replace("primary", "main")).unwrap();
    }
    let refused = page.refused(request(&page));
    assert!(
        refused.contains(&("flusso.toml".to_owned(), api::StaleChange::Changed)),
        "{refused:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
    let err = page.save(request(&page)).unwrap_err();
    let stale = err.downcast_ref::<api::Stale>().expect("stale");
    assert!(
        stale
            .files
            .iter()
            .all(|f| f.change == api::StaleChange::Deleted)
    );
    assert!(stale.files.iter().any(|f| f.path == "flusso.toml"));
    assert!(!dir.exists(), "a refused save made the folder");
    std::fs::remove_dir_all(&aside).ok();
}

/// Another page renamed an index (moving its file) or swapped two indexes'
/// files and saved: this page's diff shows flusso.toml as changed with
/// nothing planned against it, and its save is refused naming flusso.toml,
/// never a check failing against a config the page never saw.
#[test]
fn a_config_another_page_restructured_is_the_refusal_not_a_failed_check() {
    for case in ["rename", "swap"] {
        let dir = own_fixture(&format!("restructured-{case}"));
        let mut a = Page::open(&dir);
        let mut b = Page::open(&dir);
        let request = match case {
            "rename" => {
                let config = config_renamed(&a.project.config, "users", "people");
                let config = config_with(&config, &[("people", "people.schema.yml")]);
                let mut request = a.request(
                    config,
                    vec![op(
                        OpKind::Move,
                        "people",
                        "people.schema.yml",
                        Some("users.schema.yml"),
                        "people: 1\n",
                    )],
                    Vec::new(),
                );
                request.identity = identity(&a.project.config, &[Some(0), Some(1), Some(2)]);
                request
            }
            _ => {
                let config = config_with(
                    &a.project.config,
                    &[
                        ("orders", "products.schema.yml"),
                        ("products", "orders.schema.yml"),
                    ],
                );
                a.request(
                    config,
                    vec![
                        op(
                            OpKind::Move,
                            "orders",
                            "products.schema.yml",
                            Some("orders.schema.yml"),
                            "orders: 1\n",
                        ),
                        op(
                            OpKind::Move,
                            "products",
                            "orders.schema.yml",
                            Some("products.schema.yml"),
                            "products: 1\n",
                        ),
                    ],
                    Vec::new(),
                )
            }
        };
        a.save(request).unwrap();

        let edit = || {
            b.request(
                b.project.config.clone(),
                vec![op(
                    OpKind::Upsert,
                    "products",
                    "products.schema.yml",
                    None,
                    "products: b\n",
                )],
                Vec::new(),
            )
        };
        let review = review_project(&b.config_path, edit()).unwrap().diffs;
        assert_eq!(review.len(), 1, "{case}: {review:?}");
        assert_eq!(review[0].stale[0].path, "flusso.toml", "{case}");
        assert_eq!(b.refused(edit()), changed("flusso.toml"), "{case}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// A request without `digests`, with `null`, or with a field this designer
/// does not know comes from a page of another version: refused with a 400
/// that names the field and says to reload. An empty map is a request.
#[test]
fn a_request_from_another_designer_version_is_told_to_reload() {
    let config = serde_json::to_value(
        api::load_project(&fixture().join("flusso.toml"))
            .unwrap()
            .config,
    )
    .unwrap();
    for (label, body) in [
        ("missing", serde_json::json!({ "config": config })),
        (
            "null",
            serde_json::json!({ "config": config, "digests": null }),
        ),
        (
            "unknown",
            serde_json::json!({ "config": config, "digests": {}, "loaded_at_ms": 1 }),
        ),
    ] {
        let bad = api::read_save_request(body.to_string().as_bytes()).unwrap_err();
        assert!(bad.reload, "{label}");
        assert!(
            bad.message.contains("reload this page"),
            "{label}: {}",
            bad.message
        );
        let field = if label == "unknown" {
            "loaded_at_ms"
        } else {
            "digests"
        };
        assert!(bad.message.contains(field), "{label}: {}", bad.message);
    }
    let empty = serde_json::json!({ "config": config, "digests": {} });
    assert!(
        api::read_save_request(empty.to_string().as_bytes())
            .unwrap()
            .digests
            .is_empty()
    );
}

/// The refusal says why flusso.toml matters when the save leaves it out,
/// and names a file beside the project as the config does.
#[test]
fn a_refusal_names_files_as_the_config_does_and_says_why() {
    let dir = own_fixture("wording");
    let shared = dir.with_extension("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let outside = format!(
        "../{}/x.schema.yml",
        shared.file_name().unwrap().to_string_lossy()
    );
    std::fs::write(shared.join("x.schema.yml"), "users: 0\n").unwrap();
    let config_path = dir.join("flusso.toml");
    let text = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(
        &config_path,
        text.replace(
            "schema = \"users.schema.yml\"",
            &format!("schema = \"{outside}\""),
        ),
    )
    .unwrap();

    let mut page = Page::open(&dir);
    assert!(
        page.digests.contains_key(&outside),
        "{:?}",
        page.digests.keys()
    );
    std::fs::write(shared.join("x.schema.yml"), "users: theirs\n").unwrap();
    let users = op(OpKind::Upsert, "users", &outside, None, "users: 1\n");
    let request = page.request(page.project.config.clone(), vec![users], Vec::new());
    assert_eq!(page.refused(request), changed(&outside));

    std::fs::write(
        &config_path,
        format!(
            "{}\n# theirs\n",
            std::fs::read_to_string(&config_path).unwrap()
        ),
    )
    .unwrap();
    let request = page.request(
        page.project.config.clone(),
        Vec::new(),
        vec!["flusso.toml".to_owned()],
    );
    let err = page.save(request).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("Every save is checked against flusso.toml"),
        "{text}"
    );
    assert!(!text.contains("overwrite"), "{text}");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&shared).ok();
}

/// Keep the designer's save records in the build's temp folder, never in the
/// user's state folder.
fn keep_records_in_target() {
    api::use_state_dir(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("design-saves"));
}

/// A schema whose file would not load (here a `keyword` array whose `default`
/// lists an object, which the parser refuses) is refused by the review and the
/// save, and the file on disk keeps its comments: `keep` writes the canonical
/// form when the patched file does not read back, and that form would not
/// load either.
#[test]
fn a_schema_that_would_not_load_is_not_saved() {
    use config::yaml::SchemaYaml;
    use kernel::{FieldSource, GenericValue, IndexSchema, ParseFrom};

    let dir = own_fixture("not-loading");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    let text = std::fs::read_to_string(dir.join("orders.schema.yml")).unwrap();
    assert!(text.contains('#'), "the fixture keeps comments to lose");
    let mut schema = IndexSchema::try_from(SchemaYaml::try_parse(&text).unwrap()).unwrap();
    let tags = IndexSchema::try_from(
        SchemaYaml::try_parse(
            "version: 1\ntable: t\nprimary_key: id\nfields:\n- keyword: tags\n  required: false\n  array: true\n",
        )
        .unwrap(),
    )
    .unwrap();
    let mut field = tags.fields.into_iter().next().unwrap();
    let FieldSource::Column(column) = &mut field.source else {
        panic!("a column field");
    };
    column.default = Some(GenericValue::Array(vec![GenericValue::Map(
        [("a".to_owned(), GenericValue::BigInt(1))].into(),
    )]));
    schema.fields.push(field);
    refused(&dir, || SaveRequest {
        config: project.config.clone(),
        ops: vec![FileOp {
            schema: Some(schema.clone()),
            base: None,
            ..op(OpKind::Upsert, "orders", "orders.schema.yml", None, "")
        }],
        skip: Vec::new(),
        identity: None,
        digests: seen(),
    });
    std::fs::remove_dir_all(&dir).ok();
}

/// A save op carries its content only as a schema, which the save refuses
/// unless its file loads. An op with `raw` text is refused before anything is
/// read, as any unknown field is (issue #289).
#[test]
fn an_op_with_raw_text_is_refused_as_an_unknown_field() {
    let dir = own_fixture("raw");
    let project = api::load_project(&dir.join("flusso.toml")).unwrap();
    let body = serde_json::json!({
        "config": project.config,
        "digests": project.digests,
        "ops": [{
            "kind": "upsert", "index": "orders", "path": "orders.schema.yml",
            "raw": "this: [does not load\n",
        }],
    });
    let refused = api::read_save_request(&serde_json::to_vec(&body).unwrap()).unwrap_err();
    assert!(
        refused.message.contains("unknown field `raw`"),
        "{}",
        refused.message
    );
    std::fs::remove_dir_all(&dir).ok();
}
