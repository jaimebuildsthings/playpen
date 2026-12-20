use super::*;

fn load_text(case: &str, text: &str) -> Result<Config, String> {
    let file = std::env::temp_dir().join(format!("file-fence-config-{}-{case}", std::process::id()));
    std::fs::write(&file, text).unwrap();
    let loaded = load(file.to_str().unwrap());
    std::fs::remove_file(&file).unwrap();
    loaded
}

#[test]
fn the_fence_is_mounted_only_at_the_workspace_or_one_folder_in_it() {
    let at = |case: &str, mount: &str| {
        let config = serde_json::json!({ "patterns": "", "hidden": [], "mount": mount });
        load_text(case, &config.to_string())
    };
    for (case, good) in [("top", "/workspace"), ("named", "/workspace/my site")] {
        assert_eq!(at(case, good).ok().unwrap().mount, good);
    }
    for (index, bad) in [
        "",
        "/",
        "/workspace/",
        "/workspace/..",
        "/workspace/.",
        "/workspace/a/b",
        "/workspace/a\0b",
        "/workspaces",
        "/root",
        "workspace",
    ]
    .iter()
    .enumerate()
    {
        assert!(at(&format!("bad-{index}"), bad).is_err(), "{bad:?}");
    }
}

#[test]
fn git_stays_shut_unless_the_config_opens_it() {
    let config = load_text("defaults", r#"{"patterns":".env","hidden":[]}"#)
        .ok()
        .unwrap();
    assert!(!config.git_work && config.git_roots.is_empty() && config.task_command.is_empty());
    assert_eq!(config.mount, WORKSPACE);
}

#[test]
fn a_config_without_its_patterns_is_refused() {
    for (case, text) in [
        ("patterns", r#"{"hidden":[]}"#),
        ("hidden", r#"{"patterns":""}"#),
        ("cut", r#"{"patterns":""#),
    ] {
        assert!(load_text(case, text).is_err(), "{case}");
    }
    assert!(load("/no/such/config.json").is_err());
}
