use gateterm_desktop_web::configfile::{
    load_hooks_prompted, load_language, load_web_host, save, save_hooks_prompted, Editable,
};
use gateterm_desktop_web::i18n::LanguagePref;

fn edit(listen: &str, token: Option<&str>) -> Editable {
    Editable { listen: listen.parse().unwrap(), token: token.map(String::from), web_title: None, language: Default::default(), web_host: None }
}

#[test]
fn language_round_trips_without_losing_other_desktop_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "# keep this\n[desktop]\n# keep this too\nfuture_option = true\n").unwrap();
    for language in LanguagePref::ALL {
        let mut next = edit("127.0.0.1:7683", Some("fixed"));
        next.language = language;
        save(&path, &next).unwrap();
        assert_eq!(load_language(&path), language);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep this too"));
        assert!(text.contains("future_option = true"));
        // The shared server configuration must still load with desktop settings.
        let config = gateterm_server::config::Config::load(Some(path.clone())).unwrap();
        assert_eq!(config.token.as_deref(), Some("fixed"));
    }
}

#[test]
fn absent_invalid_or_unknown_language_follows_system() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert_eq!(load_language(&path), LanguagePref::Auto);
    for text in ["", "listen = '127.0.0.1:7683'", "invalid = =", "[desktop]\nlanguage = 'unknown'", "[desktop]\nlanguage = 3"] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(load_language(&path), LanguagePref::Auto);
    }
}

#[test]
fn invalid_desktop_section_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "desktop = 'custom'\n";
    std::fs::write(&path, original).unwrap();
    assert!(save(&path, &edit("127.0.0.1:7683", None)).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn preserves_comments_and_launcher_sections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"# 我手写的注释,不许动
listen = "127.0.0.1:7683"

# 启动项
[[launcher]]
name = "prod ssh"
command = ["ssh", "prod01"]
"#,
    )
    .unwrap();

    save(&path, &edit("127.0.0.1:9000", None)).unwrap();

    let out = std::fs::read_to_string(&path).unwrap();
    assert!(out.contains("# 我手写的注释,不许动"), "注释被碾掉了:\n{out}");
    assert!(out.contains("# 启动项"), "段注释被碾掉了:\n{out}");
    assert!(out.contains(r#"name = "prod ssh""#), "launcher 段丢了:\n{out}");
    assert!(out.contains(r#"listen = "127.0.0.1:9000""#), "listen 没改:\n{out}");
}

#[test]
fn creates_a_minimal_file_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("config.toml");

    save(&path, &edit("0.0.0.0:7683", Some("fixed"))).unwrap();

    let out = std::fs::read_to_string(&path).unwrap();
    assert!(out.contains(r#"listen = "0.0.0.0:7683""#), "{out}");
    assert!(out.contains(r#"token = "fixed""#), "{out}");
}

#[test]
fn clearing_the_token_removes_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "listen = \"127.0.0.1:7683\"\ntoken = \"old\"\n").unwrap();

    save(&path, &edit("127.0.0.1:7683", None)).unwrap();

    let out = std::fs::read_to_string(&path).unwrap();
    assert!(!out.contains("token"), "token 键应当被移除:\n{out}");
}

#[test]
fn a_broken_file_is_reported_and_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let broken = "listen = = =\n";
    std::fs::write(&path, broken).unwrap();

    assert!(save(&path, &edit("127.0.0.1:9000", None)).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken, "坏文件不该被改写");
}

/// 用 unix 权限位模拟「文件存在但读取失败」(权限不足、路径其实是目录等)。
/// Windows 的 ACL 权限模型没有对应的 rwx 位可以直接 chmod 出同样的
/// PermissionDenied,所以这个场景只在 unix 上覆盖。
#[cfg(unix)]
#[test]
fn unreadable_file_is_reported_and_left_untouched() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "# 我手写的注释,不许动\nlisten = \"127.0.0.1:7683\"\n";
    std::fs::write(&path, original).unwrap();

    // 去掉读权限、只留写权限:rename 只需要目录的写权限就能成功,
    // 但 read_to_string 会失败 —— 这正是要抓的场景。
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();

    let result = save(&path, &edit("127.0.0.1:9000", None));

    // 无论上面断言是否通过,先把权限改回去,否则 tempdir 清理会失败。
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert!(result.is_err(), "读取失败应当报错,而不是被当成空文件处理");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original,
        "读不出来的文件不该被静默清空"
    );
}

#[test]
fn no_temp_file_is_left_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    save(&path, &edit("127.0.0.1:7683", None)).unwrap();

    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "残留临时文件:{leftovers:?}");
}

#[test]
fn web_title_round_trips_and_can_be_cleared_without_losing_comments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "# header comment\nlisten = \"127.0.0.1:7683\"\n\n[desktop]\nlanguage = \"en\"\n\n[[launcher]]\nname = \"shell\"\ncommand = [\"bash\"]\n",
    )
    .unwrap();

    let mut next = edit("127.0.0.1:7683", Some("tok"));
    next.web_title = Some("prod-01".into());
    save(&path, &next).unwrap();

    let out = std::fs::read_to_string(&path).unwrap();
    assert!(out.contains("# header comment"), "{out}");
    assert!(out.contains(r#"web_title = "prod-01""#), "{out}");
    let cfg = gateterm_server::config::Config::load(Some(path.clone())).unwrap();
    assert_eq!(cfg.web_title.as_deref(), Some("prod-01"));

    next.web_title = None;
    save(&path, &next).unwrap();
    let cleared = std::fs::read_to_string(&path).unwrap();
    assert!(!cleared.contains("web_title"), "{cleared}");
    let cfg = gateterm_server::config::Config::load(Some(path)).unwrap();
    assert_eq!(cfg.web_title, None);
}

#[test]
fn web_host_round_trips_and_auto_removes_key_without_losing_comments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "# header comment\nlisten = \"0.0.0.0:7683\"\n\n[desktop]\n# keep this too\nlanguage = \"en\"\nfuture_option = true\n",
    )
    .unwrap();

    let mut next = edit("0.0.0.0:7683", Some("tok"));
    next.language = LanguagePref::En;
    next.web_host = Some("192.168.1.5".parse().unwrap());
    save(&path, &next).unwrap();

    assert_eq!(load_web_host(&path), Some("192.168.1.5".parse().unwrap()));
    let saved_text = std::fs::read_to_string(&path).unwrap();
    assert!(saved_text.contains("# header comment"), "{saved_text}");
    assert!(saved_text.contains("# keep this too"), "{saved_text}");
    assert!(saved_text.contains("future_option = true"), "{saved_text}");
    assert!(saved_text.contains(r#"web_host = "192.168.1.5""#), "{saved_text}");
    assert_eq!(load_language(&path), LanguagePref::En);
    gateterm_server::config::Config::load(Some(path.clone())).unwrap();

    next.web_host = None;
    save(&path, &next).unwrap();

    assert_eq!(load_web_host(&path), None);
    let cleared_text = std::fs::read_to_string(&path).unwrap();
    assert!(!cleared_text.contains("web_host"), "{cleared_text}");
    assert!(cleared_text.contains("# keep this too"), "{cleared_text}");
    assert!(cleared_text.contains("future_option = true"), "{cleared_text}");
    assert_eq!(load_language(&path), LanguagePref::En);

    std::fs::write(&path, "[desktop]\nweb_host = \"not-an-ip\"\n").unwrap();
    assert_eq!(load_web_host(&path), None);
}

#[test]
fn hooks_prompted_round_trips_and_survives_subsequent_settings_saves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(!load_hooks_prompted(&path));

    std::fs::write(
        &path,
        "# user comment\nlisten = \"127.0.0.1:7683\"\n\n[[launcher]]\nname = \"dev\"\ncommand = [\"bash\"]\n",
    )
    .unwrap();
    assert!(!load_hooks_prompted(&path));

    save_hooks_prompted(&path, true).unwrap();
    assert!(load_hooks_prompted(&path));

    // Subsequent settings save must keep hooks_prompted = true and all comments/launchers
    let mut next = edit("0.0.0.0:7683", Some("tok"));
    next.language = LanguagePref::ZhCn;
    save(&path, &next).unwrap();
    assert!(load_hooks_prompted(&path));

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("# user comment"), "{text}");
    assert!(text.contains("name = \"dev\""), "{text}");
    assert!(text.contains("hooks_prompted = true"), "{text}");
    gateterm_server::config::Config::load(Some(path)).unwrap();
}
