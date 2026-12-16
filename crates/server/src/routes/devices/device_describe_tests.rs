use super::*;
use project::ProjectStore;

#[test]
fn describe_rejects_broken_configuration_instead_of_stale_or_empty_data() {
    for file in ["project.toml", "iomap.toml", "alarms.toml"] {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("p"), "p").unwrap();
        store
            .create_device("plc1", project::Protocol::Modbus)
            .unwrap();
        std::fs::write(dir.path().join("p").join(file), "broken = [").unwrap();
        assert!(build_device_description(&store, "plc1").is_err(), "{file}");
    }
}

#[test]
fn device_describe_is_deterministic_and_redacts() {
    let dir = tempfile::tempdir().unwrap();
    // Create only scaffolds the project dir; the store used below is
    // re-opened after the config files land.
    let _ = ProjectStore::create(dir.path().join("p"), "p").unwrap();
    let root = dir.path().join("p");
    std::fs::write(
        root.join("devices/plc1.toml"),
        "name = \"plc1\"\nprotocol = \"opcua\"\nendpoint_url = \"opc.tcp://127.0.0.1:4840\"\npoll_interval_ms = 100\n\n[auth]\nkind = \"user_password\"\nusername = \"u\"\npassword = \"s3cret\"\n\n[[channels]]\nname = \"ch0\"\nnode_id = \"ns=2;i=3\"\ndata_type = \"f64\"\naccess = \"write\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("iomap.toml"),
        "[[mappings]]\napplication = \"main\"\nvariable = \"level\"\ndirection = \"input\"\ndevice = \"plc1\"\nchannel = \"ch0\"\nunit = \"%\"\ndescription = \"Tank level\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("alarms.toml"),
        "[[alarms]]\nid = \"level_high\"\nvariable = \"level\"\ncondition = \"gt\"\nlimit = 90.0\nmessage = \"Tank level high\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("project.toml"),
        "name = \"p\"\n\n[governance]\nwrite_mode = \"allowlist\"\n\n[[governance.rules]]\nvariable = \"level\"\nmax = 100.0\n",
    )
    .unwrap();
    let store = ProjectStore::open(root).unwrap();

    let a = build_device_description(&store, "plc1").unwrap();
    let b = build_device_description(&store, "plc1").unwrap();
    let ja = serde_json::to_string(&a).unwrap();
    assert_eq!(ja, serde_json::to_string(&b).unwrap(), "deterministic");

    assert_eq!(a.protocol, "opcua");
    // Secret redacted everywhere it appears.
    assert!(!ja.contains("s3cret"), "password must be redacted: {ja}");
    assert!(ja.contains("***"));
    // Binding carries the metadata.
    assert_eq!(a.bindings.len(), 1);
    assert_eq!(a.bindings[0].unit.as_deref(), Some("%"));
    assert_eq!(a.bindings[0].description.as_deref(), Some("Tank level"));
    // Related alarm + applicable governance rule included.
    assert_eq!(a.alarms.len(), 1);
    assert_eq!(a.alarms[0].id, "level_high");
    assert_eq!(a.write_mode, project::WriteMode::Allowlist);
    assert_eq!(a.write_rules.len(), 1);
    assert_eq!(a.write_rules[0].max, Some(100.0.into()));
    // Unknown device → the store error (404 path).
    assert!(build_device_description(&store, "nope").is_err());
}

/// Alarm defs read SNAPSHOT names, which are instance-qualified
/// (`main.level`) when a variable name is shared across program
/// units — describe must match those against its bindings the same
/// two-key way as write_rules. A qualified alarm on a DIFFERENT
/// application must not ride along.
#[test]
fn describe_matches_instance_qualified_alarm_variables() {
    let dir = tempfile::tempdir().unwrap();
    let _ = ProjectStore::create(dir.path().join("p"), "p").unwrap();
    let root = dir.path().join("p");
    std::fs::write(
        root.join("devices/plc1.toml"),
        "name = \"plc1\"\nprotocol = \"modbus\"\nslave_id = 1\npoll_interval_ms = 100\n\n[transport]\nkind = \"tcp\"\nhost = \"127.0.0.1\"\nport = 502\n\n[[channels]]\nname = \"ch0\"\nkind = \"holding_register\"\naddress = 0\ndata_type = \"u16\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("iomap.toml"),
        "[[mappings]]\napplication = \"main\"\nvariable = \"level\"\ndirection = \"input\"\ndevice = \"plc1\"\nchannel = \"ch0\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("alarms.toml"),
        "[[alarms]]\nid = \"level_high_qualified\"\nvariable = \"main.level\"\ncondition = \"gt\"\nlimit = 90.0\nmessage = \"Tank level high\"\n\n[[alarms]]\nid = \"foreign_level_high\"\nvariable = \"other.level\"\ncondition = \"gt\"\nlimit = 90.0\nmessage = \"Someone else's level\"\n",
    )
    .unwrap();
    let store = ProjectStore::open(root).unwrap();

    let d = build_device_description(&store, "plc1").unwrap();
    let ids: Vec<&str> = d.alarms.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["level_high_qualified"],
        "qualified alarm on the bound (application, variable) is in; \
         a foreign application's alarm is out"
    );
}

/// The redaction key set covers credential-ish keys beyond the
/// literal `password` — a protocol config gaining a token/api-key
/// field must not leak through describe. Placeholder stays visible,
/// never silent omission; non-credential keys pass untouched.
#[test]
fn redact_secrets_covers_credential_key_patterns() {
    let mut v = serde_json::json!({
        "endpoint_url": "opc.tcp://127.0.0.1:4840",
        "auth": { "kind": "user_password", "username": "u", "password": "p" },
        "Token": "t0k3n",
        "api_key": "k1",
        "broker": {
            "client_secret": "sh",
            "tls": { "private_key": "-----BEGIN..." }
        },
        "channels": [ { "name": "ch0", "apikey": "k2" } ]
    });
    redact_secrets(&mut v);
    let redacted = serde_json::Value::String("***".into());
    assert_eq!(v["auth"]["password"], redacted);
    // Case-insensitive…
    assert_eq!(v["Token"], redacted);
    // …and substring: `client_secret` / `private_key` style names.
    assert_eq!(v["api_key"], redacted);
    assert_eq!(v["broker"]["client_secret"], redacted);
    assert_eq!(v["broker"]["tls"]["private_key"], redacted);
    // Arrays are walked too.
    assert_eq!(v["channels"][0]["apikey"], redacted);
    // Non-credential keys survive verbatim.
    assert_eq!(v["auth"]["username"], "u");
    assert_eq!(v["endpoint_url"], "opc.tcp://127.0.0.1:4840");
    assert_eq!(v["channels"][0]["name"], "ch0");
}
