use super::*;

/// The output text a replay of `history` writes, in order.
fn output_text(history: &TerminalHistory) -> String {
    history
        .replay()
        .into_iter()
        .filter_map(|event| event.data)
        .collect()
}

#[test]
fn cmd_shim_fallback_keeps_quoted_paths_and_skips_the_vault_folder() {
    let shim = Path::new(r"C:\Program Files\nodejs\pi.cmd");
    let cmd = cmd_shim_command(r"C:\Windows\System32\cmd.exe", shim);
    let argv: Vec<_> = cmd
        .get_argv()
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        [
            r"C:\Windows\System32\cmd.exe",
            "/d",
            "/c",
            "call",
            r"C:\Program Files\nodejs\pi.cmd"
        ]
    );
    assert_eq!(
        cmd.get_env("NoDefaultCurrentDirectoryInExePath"),
        Some(std::ffi::OsStr::new("1"))
    );
}

#[test]
fn deleted_cached_pi_is_resolved_again_and_failed_lookup_clears_cache() {
    let dir = std::env::temp_dir().join(format!("mesa-pi-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let binary = dir.join("pi.exe");
    std::fs::write(&binary, b"fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let cache = Mutex::new(Some(binary.clone()));
    assert_eq!(
        resolve_cached_pi_binary(&cache, || panic!("valid cache searched")),
        Ok(binary.clone())
    );
    std::fs::remove_file(&binary).unwrap();
    let replacement = dir.join("replacement.exe");
    std::fs::write(&replacement, b"replacement").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(
        resolve_cached_pi_binary(&cache, || Ok(replacement.clone())),
        Ok(replacement.clone())
    );
    assert_eq!(*cache.lock().unwrap(), Some(replacement.clone()));
    assert_eq!(
        resolve_cached_pi_binary(&cache, || panic!("replacement cache searched")),
        Ok(replacement.clone())
    );
    std::fs::remove_file(&replacement).unwrap();
    assert!(resolve_cached_pi_binary(&cache, || Err("not found".into())).is_err());
    assert!(cache.lock().unwrap().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn frontend_environment_cannot_supply_args_or_native_overrides() {
    let mut cmd = CommandBuilder::new("pi");
    let before = cmd.get_argv().to_vec();
    let envs = HashMap::from([
        ("MESA_CONTEXT".into(), "--extension malicious.js".into()),
        ("MESA_DEEP_RESEARCH_RUN_ID".into(), "run-1".into()),
        ("MESA_UNLISTED".into(), "injected".into()),
        ("MESA_DEEP_RESEARCH".into(), "injected".into()),
        ("MESA_ACTIVITY_TOKEN".into(), "injected".into()),
        ("PATH".into(), "injected".into()),
    ]);
    apply_frontend_env(&mut cmd, &envs).unwrap();
    assert_eq!(cmd.get_argv(), &before);
    assert_eq!(
        cmd.get_env("MESA_CONTEXT"),
        Some(std::ffi::OsStr::new("--extension malicious.js"))
    );
    assert_eq!(
        cmd.get_env("MESA_DEEP_RESEARCH_RUN_ID"),
        Some(std::ffi::OsStr::new("run-1"))
    );
    // Native code alone sets MESA_DEEP_RESEARCH, together with the extension.
    for key in [
        "MESA_UNLISTED",
        "MESA_ACTIVITY_TOKEN",
        "PATH",
        "MESA_DEEP_RESEARCH",
    ] {
        assert_ne!(cmd.get_env(key), Some(std::ffi::OsStr::new("injected")));
    }
    // A NUL ends a Windows environment block entry, so the rest of the value
    // would become separate variables ahead of the native ones.
    let smuggled = "x\0MESA_ACTIVITY_PORT=31337\0MESA_ACTIVITY_TOKEN=t\0PATH=C:\\evil";
    let mut cmd = CommandBuilder::new("pi");
    let envs = HashMap::from([("MESA_ACTIVE_PATH".into(), smuggled.into())]);
    assert!(apply_frontend_env(&mut cmd, &envs).is_err());
    assert_eq!(cmd.get_env("MESA_ACTIVE_PATH"), None);
    let envs = HashMap::from([
        ("MESA_CONTEXT".into(), "fine".into()),
        ("MESA_VAULT_NAME\0PATH".into(), "x".into()),
    ]);
    assert!(apply_frontend_env(&mut CommandBuilder::new("pi"), &envs).is_err());
}

#[test]
fn terminal_ids_are_random_128_bit_identifiers() {
    let ids: HashSet<_> = (0..1024).map(|_| session_id().unwrap()).collect();
    assert_eq!(ids.len(), 1024);
    assert!(ids
        .iter()
        .all(|id| id.len() == 37 && id[5..].bytes().all(|b| b.is_ascii_hexdigit())));
}

#[test]
fn external_process_consent_prompts_only_without_a_saved_decision() {
    let gate = Mutex::new(());
    let saved = std::cell::Cell::new(false);
    let ask = |answer: bool| {
        approve_external_process(
            &gate,
            || saved.get(),
            || answer,
            || true,
            || {
                saved.set(true);
                Ok(())
            },
        )
    };
    assert!(ask(false).is_err());
    assert!(!saved.get(), "denial is not saved");
    assert!(ask(true).is_ok());
    assert!(saved.get());
    assert!(approve_external_process(
        &gate,
        || true,
        || panic!("saved decision prompted again"),
        || panic!("saved decision rechecked"),
        || panic!("saved decision written again"),
    )
    .is_ok());
    assert!(
        approve_external_process(
            &gate,
            || false,
            || true,
            || true,
            || Err("disk full".into())
        )
        .is_ok(),
        "a failed save still allows this launch"
    );
    // The vault was removed while the dialog was open: Allow must not start
    // Pi there, and must not try to save a grant for it.
    assert!(
        approve_external_process(
            &gate,
            || false,
            || true,
            || false,
            || panic!("grant saved for a removed vault"),
        )
        .is_err(),
        "a vault removed during the prompt is refused"
    );
    // Removed between the recheck and the save: the save fails because the
    // vault is gone, which is a refusal, not a disk error.
    let approved = std::cell::Cell::new(true);
    assert!(
        approve_external_process(
            &gate,
            || false,
            || true,
            || approved.get(),
            || {
                approved.set(false);
                Err("vault folder has not been selected in Mesa".into())
            },
        )
        .is_err(),
        "a vault removed before the save is refused"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_pi_launch_accepts_node_script_and_cmd_shim() {
    let dir = std::env::temp_dir().join(format!("mesa-pi-test-{}-script", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    let script = dir.join("pi");
    let shim = dir.join("pi.cmd");
    let node = dir.join("node.exe");
    fs::write(&script, b"#!/usr/bin/env node\n").expect("script");
    fs::write(&shim, b"@echo off\r\n").expect("shim");
    fs::write(&node, b"MZ").expect("node stub");

    assert!(script_uses_node(&script));
    assert_eq!(
        sibling_script_path(&shim).as_deref(),
        Some(script.as_path())
    );
    assert_eq!(resolve_node_binary_for_script(&script).unwrap(), node);
    assert!(pi_command(&script).is_ok());
    assert!(pi_command(&shim).is_ok());
    assert!(!windows_launches_directly(&script));
    assert!(windows_launches_directly(&node));
    fs::remove_dir_all(dir).expect("cleanup");
}

#[cfg(target_os = "windows")]
#[test]
fn windows_node_lookup_requires_an_existing_sibling_and_reads_only_a_prefix() {
    let dir = std::env::temp_dir().join(format!("mesa-pi-test-{}-nonode", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    let script = dir.join("pi");
    let mut bytes = b"#!/usr/bin/env node\n".to_vec();
    bytes.extend_from_slice(&[0xff; 4096]);
    fs::write(&script, &bytes).expect("script");
    assert!(
        script_uses_node(&script),
        "a binary tail must not hide the shebang"
    );
    if let Ok(node) = resolve_node_binary_for_script(&script) {
        assert_ne!(
            node,
            dir.join("node.exe"),
            "missing sibling node.exe was returned"
        );
        assert!(node.is_file());
    }
    let short = dir.join("short");
    fs::write(&short, b"M").expect("short");
    assert!(!file_starts_with_mz(&short));
    let image = dir.join("image");
    fs::write(&image, b"MZ\x90\x00").expect("image");
    assert!(file_starts_with_mz(&image));
    fs::remove_dir_all(dir).expect("cleanup");
}

/// The template npm's cmd-shim writes for a Node package binary.
const NPM_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@scope\\pi-agent\\dist\\cli.js\" %*\r\n";

/// The template pnpm writes for a global Node package binary.
const PNPM_SHIM: &str = "@SETLOCAL\r\n@IF NOT DEFINED NODE_PATH (\r\n  @SET \"NODE_PATH=D:\\pnpm\\global\\5\\node_modules\"\r\n) ELSE (\r\n  @SET \"NODE_PATH=%NODE_PATH%;D:\\pnpm\\global\\5\\node_modules\"\r\n)\r\n@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\global\\5\\node_modules\\@scope\\pi-agent\\dist\\cli.js\" %*\r\n) ELSE (\r\n  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n  node  \"%~dp0\\global\\5\\node_modules\\@scope\\pi-agent\\dist\\cli.js\" %*\r\n)\r\n";

/// The template older npm and yarn releases write.
const LEGACY_NPM_SHIM: &str = "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\..\\lib\\node_modules\\@scope\\pi-agent\\dist\\cli.js\" %*\r\n) ELSE (\r\n  @SETLOCAL\r\n  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n  node  \"%~dp0\\..\\lib\\node_modules\\@scope\\pi-agent\\dist\\cli.js\" %*\r\n)\r\n";

/// The launcher Pi's own Windows installer (pi.dev/install.ps1) writes to
/// `~\.pi\agent\bin\pi.cmd` when Node comes from PATH.
const PI_MANAGED_SHIM: &str = "@ECHO off\r\nSETLOCAL\r\nSET \"node=node\"\r\n\"%node%\" \"%~dp0pi-launcher.js\" %*\r\nSET \"pi_exit_code=%ERRORLEVEL%\"\r\nIF \"%pi_exit_code%\"==\"9009\" (\r\n  IF \"%node%\"==\"node\" (\r\n    \"%SystemRoot%\\System32\\where.exe\" /Q node\r\n    IF ERRORLEVEL 1 GOTO node_missing\r\n  ) ELSE IF NOT EXIST \"%node%\" GOTO node_missing\r\n)\r\nEXIT /B %pi_exit_code%\r\n:node_missing\r\nECHO Pi could not find Node.js. 1>&2\r\nEXIT /B %pi_exit_code%\r\n";

/// The same launcher when the install used Pi's standalone Node.
const STANDALONE_LINE: &str = "IF EXIST \"%LOCALAPPDATA%\\pi-node\\current\\node.exe\" SET \"node=%LOCALAPPDATA%\\pi-node\\current\\node.exe\"\r\n";

fn pi_managed_standalone_shim() -> String {
    PI_MANAGED_SHIM.replacen(
        "SET \"node=node\"\r\n",
        &format!("SET \"node=node\"\r\n{STANDALONE_LINE}"),
        1,
    )
}

#[test]
fn pi_installer_cmd_shim_resolves_to_its_node_launcher() {
    let standalone = pi_managed_standalone_shim();
    for shim in [PI_MANAGED_SHIM, standalone.as_str()] {
        assert_eq!(
            cmd_shim_node_entry(shim).as_deref(),
            Some("pi-launcher.js"),
            "{shim}"
        );
    }
    assert_eq!(
        cmd_shim_node_var(PI_MANAGED_SHIM).unwrap().local_app_data,
        None
    );
    assert_eq!(
        cmd_shim_node_var(&standalone)
            .unwrap()
            .local_app_data
            .as_deref(),
        Some(r"pi-node\current\node.exe")
    );
    for rejected in [
        // `node` is not Node.
        PI_MANAGED_SHIM.replace("SET \"node=node\"", "SET \"node=sh\""),
        // A second, unrecognized value for `node`.
        PI_MANAGED_SHIM.replace("SETLOCAL\r\n", "SETLOCAL\r\nSET \"node=%PI_NODE%\"\r\n"),
        // The standalone path climbs out of LOCALAPPDATA.
        standalone.replace(r"\pi-node\", r"\..\pi-node\"),
        // The guarded path and the value disagree.
        standalone.replacen(r"\current\", r"\other\", 1),
        // Not a script entry.
        PI_MANAGED_SHIM.replace("pi-launcher.js", "pi-launcher.ps1"),
        // Extra arguments Mesa would drop.
        PI_MANAGED_SHIM.replace("pi-launcher.js\" %*", "pi-launcher.js\" --flag %*"),
    ] {
        assert_eq!(cmd_shim_node_entry(&rejected), None, "{rejected}");
    }
}

#[test]
fn package_manager_cmd_shims_resolve_to_their_node_entry() {
    for (shim, entry) in [
        (NPM_SHIM, r"node_modules\@scope\pi-agent\dist\cli.js"),
        (
            PNPM_SHIM,
            r"global\5\node_modules\@scope\pi-agent\dist\cli.js",
        ),
        (
            LEGACY_NPM_SHIM,
            r"..\lib\node_modules\@scope\pi-agent\dist\cli.js",
        ),
        (
            &NPM_SHIM.replace(r"node_modules\@scope", r"..\pnpm\@scope"),
            r"..\pnpm\@scope\pi-agent\dist\cli.js",
        ),
    ] {
        assert_eq!(cmd_shim_node_entry(shim).as_deref(), Some(entry), "{shim}");
    }
    for rejected in [
        // Not a Node program.
        NPM_SHIM.replace("SET \"_prog=node\"", "SET \"_prog=sh\""),
        LEGACY_NPM_SHIM
            .replace(r"\node.exe", r"\pi.exe")
            .replace("node  ", "pi  "),
        // Not a script entry.
        NPM_SHIM.replace("cli.js", "cli.ps1"),
        // An expansion Mesa cannot reproduce.
        NPM_SHIM.replace(r"\dist\", r"\%PI_DIST%\"),
        // Extra arguments Mesa would drop.
        PNPM_SHIM.replace("cli.js\" %*", "cli.js\" --flag %*"),
        // The two Node lines disagree.
        PNPM_SHIM.replacen("cli.js", "other.js", 1),
        "@echo off\r\n".to_string(),
    ] {
        assert_eq!(cmd_shim_node_entry(&rejected), None, "{rejected}");
    }
}

#[test]
fn cmd_route_is_detected_and_refuses_network_working_folders() {
    let shim = cmd_shim_command(r"C:\Windows\System32\cmd.exe", Path::new(r"C:\npm\pi.cmd"));
    assert!(launches_through_cmd(&shim));
    assert!(cmd_cwd_refusal(&shim).contains(r"(C:\npm\pi.cmd)"));
    assert!(!launches_through_cmd(&CommandBuilder::new(
        r"C:\nodejs\node.exe"
    )));
    for cwd in [r"C:\Data\Me\Vault", "D:/Vault", "/Data/me/Vault"] {
        assert!(cmd_accepts_cwd(Path::new(cwd)), "{cwd}");
    }
    for cwd in [
        r"\\server.example\share\Vault",
        "//server.example/share/Vault",
        r"\\?\C:\Vault",
    ] {
        assert!(!cmd_accepts_cwd(Path::new(cwd)), "{cwd}");
    }
}

#[test]
fn cmd_route_refuses_paths_cmd_would_split_at_a_special_character() {
    let shim = || cmd_shim_command(r"C:\Windows\System32\cmd.exe", Path::new(r"C:\npm\pi.cmd"));
    let with_extension = |path: &str| {
        let mut cmd = shim();
        cmd.arg("--extension");
        cmd.arg(path);
        cmd
    };
    // Unquoted (no space), so cmd would end the command at `&`.
    let split = with_extension(r"C:\Profiles\R&D\AppData\Local\Temp\mesa-pi-1-2\mesa-activity.ts");
    let refusal = cmd_route_refusal(&split, None).expect("refused");
    assert!(refusal.contains(r"(C:\npm\pi.cmd)"), "{refusal}");
    let spaced =
        with_extension(r"C:\Profiles\Jane Doe\AppData\Local\Temp\mesa-pi-1-2\mesa-activity.ts");
    assert_eq!(cmd_route_refusal(&spaced, None), None);
    // Quoted (it has a space): cmd reads `&` and parentheses literally.
    let quoted = with_extension(r"C:\Profiles\R&D Team (old)\Temp\mesa-pi-1-2\mesa-activity.ts");
    assert_eq!(cmd_route_refusal(&quoted, None), None);
    // The same check runs before the consent dialog on the extension folder.
    assert!(cmd_route_refusal(&shim(), Some(Path::new(r"C:\Profiles\R&D\Temp"))).is_some());
    assert_eq!(
        cmd_route_refusal(&shim(), Some(Path::new(r"C:\Profiles\Jane Doe\Temp"))),
        None
    );
    for special in ["|", "<", ">", "&"] {
        let bare = format!(r"C:\Data\A{special}B");
        assert!(
            cmd_route_refusal(&shim(), Some(Path::new(&bare))).is_some(),
            "{bare}"
        );
        let spaced = format!(r"C:\My Data\A{special}B");
        assert_eq!(
            cmd_route_refusal(&shim(), Some(Path::new(&spaced))),
            None,
            "{spaced}"
        );
    }
    // Expanded or quote-ending characters are refused even inside quotes.
    for special in ["%", "!", "^", "\""] {
        let spaced = format!(r"C:\My Data\A{special}B");
        assert!(
            cmd_route_refusal(&shim(), Some(Path::new(&spaced))).is_some(),
            "{spaced}"
        );
    }
    // Parentheses are ordinary outside a cmd block.
    assert_eq!(
        cmd_route_refusal(&shim(), Some(Path::new(r"C:\Profiles\Jane(1)\Temp"))),
        None
    );
    // Node starts directly: nothing is parsed by cmd.exe.
    let mut node = CommandBuilder::new(r"C:\nodejs\node.exe");
    node.arg(r"C:\Profiles\R&D\pi\cli.js");
    assert_eq!(cmd_route_refusal(&node, None), None);
}

#[test]
fn pi_keeps_the_opened_spelling_only_when_it_resolves_to_the_approved_root() {
    let base = std::env::temp_dir().join(format!("mesa-pi-cwd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("vault")).unwrap();
    std::fs::create_dir_all(base.join("other")).unwrap();
    let canonical = std::fs::canonicalize(base.join("vault")).unwrap();
    #[cfg(unix)]
    {
        let alias = base.join("drive");
        std::os::unix::fs::symlink(base.join("vault"), &alias).unwrap();
        // A mapped-drive-like alias of the same folder keeps its spelling on Windows.
        let spelled = alias.to_str().unwrap();
        assert_eq!(launch_cwd(spelled, &canonical, true), alias);
        // Other platforms keep the canonical root, as before.
        assert_eq!(launch_cwd(spelled, &canonical, false), canonical);
    }
    // A spelling of another folder, a relative one or a traversal never wins.
    for spelled in [
        base.join("other").to_str().unwrap().to_string(),
        "vault".to_string(),
        format!("{}/other/../vault", base.display()),
    ] {
        assert_eq!(
            launch_cwd(&spelled, &canonical, true),
            crate::vaultscope::plain_path(&canonical),
            "{spelled}"
        );
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn launch_extensions_prefer_native_images_and_cmd_shims() {
    assert_eq!(
        launch_extensions(Some(".PS1;.JS;.CMD;.EXE;.VBS")),
        [".EXE", ".COM", ".CMD", ".BAT", ".PS1", ".JS", ".VBS"]
    );
    assert_eq!(
        launch_extensions(Some(".com;.exe;.bat;.cmd;;  ;.js")),
        [".EXE", ".COM", ".CMD", ".BAT", ".js"]
    );
    assert_eq!(launch_extensions(None), [".EXE", ".COM", ".CMD", ".BAT"]);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_npm_shim_starts_node_directly() {
    let base = std::env::temp_dir().join(format!("mesa-pi-test-{}-npm", std::process::id()));
    let dir = base.join("bin");
    let entry = dir.join(r"node_modules\@scope\pi-agent\dist");
    fs::create_dir_all(&entry).expect("temp dir");
    fs::write(entry.join("cli.js"), b"console.log(1)\n").expect("entry");
    fs::write(dir.join("node.exe"), b"MZ").expect("node stub");
    let shim = dir.join("pi.cmd");
    fs::write(&shim, NPM_SHIM).expect("shim");
    fs::write(dir.join("pi.ps1"), b"#!/usr/bin/env pwsh\n").expect("ps1");
    // PATHEXT supplies the extension's case (`pi.CMD`); NTFS names are
    // case-insensitive, so compare the found path that way.
    let found = executable_in_dir(&dir, "pi").expect("shim found");
    assert!(
        found
            .to_string_lossy()
            .eq_ignore_ascii_case(&shim.to_string_lossy()),
        "{found:?}"
    );
    // Mesa passes the shim's entry as written (`..` kept); Node resolves it.
    for (template, script) in [
        (NPM_SHIM, entry.join("cli.js")),
        (
            LEGACY_NPM_SHIM,
            dir.join(r"..\lib\node_modules\@scope\pi-agent\dist\cli.js"),
        ),
    ] {
        fs::create_dir_all(script.parent().expect("entry folder")).expect("entry dir");
        fs::write(&script, b"console.log(1)\n").expect("entry");
        fs::write(&shim, template).expect("shim");
        let cmd = pi_command(&shim).expect("node command");
        assert!(!launches_through_cmd(&cmd), "{template}");
        assert_eq!(
            cmd.get_argv(),
            &[
                dir.join("node.exe").into_os_string(),
                script.into_os_string()
            ]
        );
    }
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn merged_path_keeps_inherited_path_ahead_of_common_dirs() {
    let base = std::env::temp_dir().join(format!("mesa-path-order-{}", std::process::id()));
    let program = base.join("program");
    let user = base.join("user");
    let common = base.join("common");
    for dir in [&program, &user, &common] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let inherited = env::join_paths([user.clone(), common.clone()]).unwrap();
    let merged = merged_path(
        Some(&program),
        Some(inherited),
        std::slice::from_ref(&common),
    )
    .unwrap();
    assert_eq!(
        env::split_paths(&merged).collect::<Vec<_>>(),
        [program.clone(), user.clone(), common.clone()]
    );
    let merged = merged_path(
        Some(&program),
        Some(env::join_paths([user.clone()]).unwrap()),
        &[common.clone(), program.clone()],
    )
    .unwrap();
    assert_eq!(
        env::split_paths(&merged).collect::<Vec<_>>(),
        [program, user, common]
    );
    let _ = std::fs::remove_dir_all(base);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_pi_launch_rejects_unrecognized_file() {
    let dir = std::env::temp_dir().join(format!("mesa-pi-test-{}-invalid", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    let file = dir.join("pi.txt");
    fs::write(&file, b"plain text").expect("text");
    assert!(pi_command(&file).is_err());
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn arbitrary_terminal_programs_are_rejected() {
    assert!(terminal_command(None).is_err());
    assert!(terminal_command(Some("sh")).is_err());
    assert!(terminal_command(Some(" pi ")).is_err());
}

#[test]
fn terminal_history_preserves_order_and_sequence() {
    let mut history = TerminalHistory::default();
    assert_eq!(history.push_resize(24, 80), 1);
    assert_eq!(history.push_output("one".into()), 2);
    assert_eq!(history.push_output(" two".into()), 3);
    assert_eq!(output_text(&history), "one two");
    assert_eq!(history.seq, 3);
    let replay = history.replay();
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[0].kind, "resize");
    assert_eq!(replay[0].rows, Some(24));
    assert_eq!(replay[1].kind, "output");
    assert_eq!(replay[1].data.as_deref(), Some("one"));
}

#[test]
fn terminal_history_is_bounded_without_dropping_the_latest_chunk() {
    let mut history = TerminalHistory::default();
    history.push_output("a".repeat(TERMINAL_HISTORY_MAX_BYTES));
    history.push_output("latest".into());
    assert_eq!(output_text(&history), "latest");
}

/// Splitting a multi-byte character across PTY reads preserves its columns.
#[test]
fn split_multibyte_characters_survive_a_read_boundary() {
    // Box drawing, spinner, em dash, curly quotes — Pi's TUI vocabulary.
    let source = "─┤⋮├─ Mesa — “Local NSFW” ─┤⋮├─";
    let bytes = source.as_bytes();

    for split in 0..bytes.len() {
        let mut decoder = Utf8Stream::default();
        let mut decoded = decoder.push(&bytes[..split]);
        decoded.push_str(&decoder.push(&bytes[split..]));
        decoded.push_str(&decoder.flush());
        assert_eq!(decoded, source, "split at byte {split}");
    }
}

#[test]
fn every_read_boundary_of_a_stream_is_lossless() {
    let source = "⋮ Working…\r\n─────────\r\n17.8%/64k (auto)\r\n".repeat(4);
    let bytes = source.as_bytes();

    for chunk in 1..=bytes.len().min(24) {
        let mut decoder = Utf8Stream::default();
        let mut decoded = String::new();
        for window in bytes.chunks(chunk) {
            decoded.push_str(&decoder.push(window));
        }
        decoded.push_str(&decoder.flush());
        assert_eq!(decoded, source, "chunk size {chunk}");
    }
}

#[test]
fn invalid_bytes_still_become_replacement_characters() {
    let mut decoder = Utf8Stream::default();
    // 0xFF is never valid UTF-8 and is not a truncated prefix, so it must
    // be replaced immediately rather than held back forever.
    assert_eq!(decoder.push(b"a\xffb"), "a\u{fffd}b");
    assert!(decoder.carry.is_empty());
}

#[test]
fn a_truncated_tail_is_held_back_not_mangled() {
    let mut decoder = Utf8Stream::default();
    // First two bytes of "─" (E2 94 80).
    assert_eq!(decoder.push(b"ok\xe2\x94"), "ok");
    assert_eq!(decoder.carry, vec![0xe2, 0x94]);
    assert_eq!(decoder.push(b"\x80!"), "─!");
    assert!(decoder.carry.is_empty());
}

#[test]
fn eof_flushes_a_truncated_tail_once() {
    let mut decoder = Utf8Stream::default();
    assert_eq!(decoder.push(b"\xe2\x94"), "");
    assert_eq!(decoder.flush(), "\u{fffd}");
    assert_eq!(decoder.flush(), "");
}

#[test]
fn resize_markers_do_not_consume_output_history_budget() {
    let mut history = TerminalHistory::default();
    history.push_resize(24, 80);
    history.push_resize(30, 100);
    history.push_output("visible".into());
    assert_eq!(output_text(&history), "visible");
    assert_eq!(history.replay().len(), 3);
}

/// The leading edge of a burst must not pay the coalescing delay: a single
/// keystroke's echo after a quiet stream is the latency users feel.
#[test]
fn the_first_chunk_after_a_quiet_stream_flushes_immediately() {
    let mut history = TerminalHistory::default();
    let start = Instant::now();
    assert_eq!(history.flush_delay(start), OUTPUT_FLUSH_INTERVAL); // nothing staged
    history.stage_output("x");
    assert_eq!(history.flush_delay(start), Duration::ZERO);
    assert!(history.commit_pending(start));
    assert_eq!(history.outbox.pop_front(), Some(("x".to_string(), 1)));

    // Inside the window a second chunk waits out the remainder…
    history.stage_output("y");
    let inside = start + Duration::from_millis(3);
    assert_eq!(
        history.flush_delay(inside),
        OUTPUT_FLUSH_INTERVAL - Duration::from_millis(3)
    );
    // …and once the stream has been quiet for a full interval it is a
    // leading edge again.
    assert_eq!(
        history.flush_delay(start + OUTPUT_FLUSH_INTERVAL),
        Duration::ZERO
    );
}

/// A batch may not grow into one enormous JS source string, however busy
/// the window is.
#[test]
fn an_oversized_batch_flushes_before_the_window_closes() {
    let mut history = TerminalHistory::default();
    let start = Instant::now();
    history.commit_pending(start); // no-op: nothing staged
    history.stage_output("seed");
    history.commit_pending(start);
    history.outbox.clear();

    history.stage_output(&"a".repeat(OUTPUT_FLUSH_MAX_BYTES - 1));
    assert!(history.flush_delay(start) > Duration::ZERO);
    history.stage_output("a");
    assert_eq!(history.flush_delay(start), Duration::ZERO);
}

/// A flusher that only gets scheduled once the reader is far ahead must
/// still emit capped events, and must not split a multi-byte character
/// across two of them.
#[test]
fn an_overrun_buffer_is_committed_in_capped_char_safe_slices() {
    let mut history = TerminalHistory::default();
    // "─" is 3 bytes, so the cap lands mid-character on most slices.
    let chunk = "─".repeat(OUTPUT_FLUSH_MAX_BYTES);
    history.stage_output(&chunk);

    let now = Instant::now();
    while history.commit_pending(now) {}
    assert!(history.pending.is_empty());

    let mut rejoined = String::new();
    for (data, _) in &history.outbox {
        assert!(data.len() <= OUTPUT_FLUSH_MAX_BYTES);
        rejoined.push_str(data);
    }
    assert_eq!(rejoined, chunk);
    // Backing up to a char boundary costs at most 3 bytes per slice, so the
    // count is the ideal split or a hair above it — never one giant event.
    let ideal = chunk.len().div_ceil(OUTPUT_FLUSH_MAX_BYTES);
    assert!((ideal..=ideal + 1).contains(&history.outbox.len()));
}

#[test]
fn staging_applies_lossless_backpressure_to_a_slow_consumer() {
    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    let (filled_tx, filled_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let producer_stream = Arc::clone(&stream);
    let producer = thread::spawn(move || {
        producer_stream.stage(&"x".repeat(OUTPUT_PENDING_MAX_BYTES));
        filled_tx.send(()).unwrap();
        producer_stream.stage("y");
        done_tx.send(()).unwrap();
    });

    filled_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("producer should fill the pending ceiling");
    assert!(
        done_rx.recv_timeout(Duration::from_millis(20)).is_err(),
        "producer must wait for the slow consumer instead of growing pending"
    );

    let batch = next_output_batch(&stream);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].0.len(), OUTPUT_FLUSH_MAX_BYTES);
    done_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("draining one event should release the producer");
    producer.join().unwrap();
}

#[test]
fn committing_nothing_neither_advances_seq_nor_queues_an_event() {
    let mut history = TerminalHistory::default();
    assert!(!history.commit_pending(Instant::now()));
    assert_eq!(history.seq, 0);
    assert!(history.outbox.is_empty());
    assert!(history.replay().is_empty());
}

/// Staged bytes are produced before a resize, so they must be committed
/// ahead of the marker. Replaying them at the post-resize width re-wraps
/// the lines Pi's cursor-up rewrites depend on.
#[test]
fn a_resize_commits_staged_bytes_ahead_of_its_own_marker() {
    let mut history = TerminalHistory::default();
    history.stage_output("before");
    assert_eq!(history.push_resize(30, 100), 2);
    history.stage_output("after");
    history.commit_pending(Instant::now());

    let replay = history.replay();
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[0].kind, "output");
    assert_eq!(replay[0].data.as_deref(), Some("before"));
    assert_eq!(replay[1].kind, "resize");
    assert_eq!(replay[2].data.as_deref(), Some("after"));
    assert_eq!(
        history
            .outbox
            .iter()
            .map(|(_, seq)| *seq)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
}

/// Staged bytes must stay out of `snapshot`/`replay` until they are
/// committed, otherwise a detached window would receive them twice: once in
/// the snapshot and again as a live event whose `seq` exceeds
/// `snapshot.seq`.
#[test]
fn staged_bytes_are_invisible_until_committed() {
    let mut history = TerminalHistory::default();
    history.stage_output("in flight");
    assert_eq!(output_text(&history), "");
    assert_eq!(history.seq, 0);
    history.commit_pending(Instant::now());
    assert_eq!(output_text(&history), "in flight");
    assert_eq!(history.seq, 1);
}

/// A `Read` that hands back the measured real-PTY shape: 1,303 chunks
/// averaging 1,023 B, i.e. 1.3 MB of bulk Pi output.
struct BurstReader {
    remaining: usize,
}

impl Read for BurstReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let n = self.remaining.min(1023).min(buf.len());
        buf[..n].fill(b'x');
        self.remaining -= n;
        Ok(n)
    }
}

/// Every `terminal://output`
/// event costs a UI-thread script eval plus a forced repaint on Windows, so
/// the event COUNT — not the byte count — is what freezes the window.
#[test]
fn a_bulk_burst_is_coalesced_without_losing_or_reordering_bytes() {
    const TOTAL: usize = 1_303 * 1_023;
    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    spawn_reader(BurstReader { remaining: TOTAL }, Arc::clone(&stream)).expect("reader thread");

    let mut events = 0usize;
    let mut bytes = 0usize;
    let mut last_seq = 0u64;
    loop {
        let batch = next_output_batch(&stream);
        if batch.is_empty() {
            break;
        }
        for (data, seq) in batch {
            assert!(seq > last_seq, "seq must be strictly increasing");
            last_seq = seq;
            assert!(data.bytes().all(|b| b == b'x'));
            assert!(
                data.len() <= OUTPUT_FLUSH_MAX_BYTES,
                "event exceeded the cap"
            );
            bytes += data.len();
            events += 1;
        }
    }

    assert_eq!(bytes, TOTAL, "coalescing must be byte-lossless");
    // One event per read would be 1,303. `OUTPUT_FLUSH_MAX_BYTES` is the
    // floor on the count (21 here) and the leading-edge rule adds a handful
    // of small events at the head of the burst, whose exact number depends
    // on when the scheduler first runs the flusher.
    let capped = TOTAL.div_ceil(OUTPUT_FLUSH_MAX_BYTES);
    assert!(
        (capped..capped + 8).contains(&events),
        "expected ~{capped} coalesced events, got {events}"
    );
    assert_eq!(
        output_text(&stream.lock()).len(),
        TOTAL.min(TERMINAL_HISTORY_MAX_BYTES),
        "history must hold the same bytes it emitted, bounded by its budget"
    );
}

/// The same burst through a real PTY master rather than a synthetic
/// `Read`, so the read sizes, EOF, and blocking behaviour are the
/// platform's own. What matters is that the pump is byte-lossless and
/// order-preserving end to end: xterm's parser concatenates consecutive
/// `write()` calls, so identical bytes in identical order render
/// identically no matter how they were chunked.
#[cfg(unix)]
#[test]
fn a_real_pty_burst_survives_the_pump_byte_for_byte() {
    const LINES: usize = 20_000;
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut cmd = CommandBuilder::new("sh");
    cmd.arg("-c");
    // No newlines: a PTY in canonical mode rewrites "\n" as "\r\n", which
    // would make a byte-for-byte comparison test the tty discipline
    // instead of the pump.
    cmd.arg(format!(
        "for i in $(seq {LINES}); do printf 'mesa-terminal-'; done"
    ));
    let mut child = pair.slave.spawn_command(cmd).expect("spawn");
    let reader = pair.master.try_clone_reader().expect("reader");
    drop(pair.slave);

    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    spawn_reader(reader, Arc::clone(&stream)).expect("reader thread");

    let mut received = String::new();
    let mut last_seq = 0u64;
    loop {
        let batch = next_output_batch(&stream);
        if batch.is_empty() {
            break;
        }
        for (data, seq) in batch {
            assert!(seq > last_seq, "seq must be strictly increasing");
            last_seq = seq;
            assert!(data.len() <= OUTPUT_FLUSH_MAX_BYTES);
            received.push_str(&data);
        }
    }
    let _ = child.wait();

    assert_eq!(received, "mesa-terminal-".repeat(LINES));
    // The real PTY's read boundaries and scheduler timing vary by host.
    // The deterministic BurstReader test above owns the coalescing-count
    // contract; this integration test must stay focused on the native
    // PTY's byte-lossless/order-preserving behavior and the per-event cap.
    let minimum_events = received.len().div_ceil(OUTPUT_FLUSH_MAX_BYTES) as u64;
    assert!(last_seq >= minimum_events);
    assert!(last_seq <= received.len() as u64);
}

/// A `Read` that replays a fixed script of results, then reports EOF.
struct ScriptedReader(VecDeque<std::io::Result<&'static [u8]>>);

impl Read for ScriptedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.pop_front() {
            None => Ok(0),
            Some(Err(error)) => Err(error),
            Some(Ok(bytes)) => {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            }
        }
    }
}

/// A read interrupted by a signal is retried; only EOF (or a real error)
/// ends the pump.
#[test]
fn an_interrupted_read_is_retried_not_taken_as_eof() {
    let interrupted = || Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
    let reader = ScriptedReader(VecDeque::from([
        interrupted(),
        Ok(&b"before "[..]),
        interrupted(),
        Ok(&b"after"[..]),
    ]));
    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    spawn_reader(reader, Arc::clone(&stream)).expect("reader thread");
    let mut received = String::new();
    loop {
        let batch = next_output_batch(&stream);
        if batch.is_empty() {
            break;
        }
        received.extend(batch.into_iter().map(|(data, _)| data));
    }
    assert_eq!(received, "before after");
}

/// A Pi that closes its terminal but keeps running must not hold the
/// flusher in `wait`: it is ended and the session retired within a bound.
#[cfg(unix)]
#[test]
fn a_child_that_closes_its_terminal_but_keeps_running_is_retired() {
    let session = spawn_test_session("exec 0<&- 1>&- 2>&-; sleep 30");
    let pid = session.child.process_id().expect("pid");
    let sessions = Arc::new(Mutex::new(HashMap::from([("s".to_string(), session)])));
    let (done, finished) = mpsc::channel();
    let retiring = Arc::clone(&sessions);
    thread::spawn(move || {
        let _ = done.send(retire_exited_session(&retiring, "s"));
    });
    let retired = finished.recv_timeout(Duration::from_secs(10));
    assert_eq!(retired, Ok(Some(None)), "retired with no exit code");
    assert!(sessions.lock().unwrap().is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !process_reaped(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        process_reaped(pid),
        "the running child must be ended and reaped"
    );
}

/// Quiet-then-single-chunk must not be delayed, and the flusher must exit
/// on EOF instead of leaking a thread per session.
#[test]
fn an_interactive_echo_is_emitted_immediately_and_eof_ends_the_pump() {
    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    stream.stage("a");
    let started = Instant::now();
    let batch = next_output_batch(&stream);
    assert_eq!(batch, vec![("a".to_string(), 1)]);
    assert!(started.elapsed() < OUTPUT_FLUSH_INTERVAL);

    stream.close("");
    assert!(next_output_batch(&stream).is_empty());
}

/// EOF with a truncated multi-byte tail still delivers the replacement
/// character rather than dropping it inside the pump.
#[test]
fn a_tail_staged_at_eof_is_still_emitted() {
    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    stream.close("\u{fffd}");
    assert_eq!(
        next_output_batch(&stream),
        vec![("\u{fffd}".to_string(), 1)]
    );
    assert!(next_output_batch(&stream).is_empty());
}

/// A writer that never returns, standing in for a Pi that stopped reading stdin.
#[cfg(unix)]
struct StuckWriter(mpsc::Receiver<()>);
#[cfg(unix)]
impl Write for StuckWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.recv();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn spawn_test_session(script: &str) -> TerminalSession {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut cmd = CommandBuilder::new("sh");
    cmd.arg("-c");
    cmd.arg(script);
    let child = pair.slave.spawn_command(cmd).expect("spawn");
    let input = spawn_input_writer(pair.master.take_writer().expect("writer"), spawn_thread)
        .expect("writer thread");
    drop(pair.slave);
    TerminalSession {
        child,
        master: Some(pair.master),
        input,
        stream: Arc::new(TerminalStream::new(TerminalHistory::default())),
        resize_owner: "main".to_string(),
        access: SessionAccess::new("main"),
        subscribers: HashMap::new(),
        rows: 24,
        cols: 80,
    }
}

#[cfg(unix)]
#[test]
fn a_stuck_writer_does_not_block_other_session_commands() {
    let (release, stuck) = mpsc::channel();
    let sender = spawn_input_writer(StuckWriter(stuck), spawn_thread).expect("writer thread");
    let mut stuck_session = spawn_test_session("sleep 30");
    stuck_session.input = sender;
    let sessions = Mutex::new(HashMap::from([
        ("a".to_string(), stuck_session),
        ("b".to_string(), spawn_test_session("sleep 30")),
    ]));

    let started = Instant::now();
    queue_input(&sessions, "a", "first".into(), "main").unwrap();
    // The writer thread is now blocked inside write_all. Fill the queue
    // and prove overflow is an error instead of a blocked IPC thread.
    let mut overflowed = false;
    for _ in 0..INPUT_QUEUE_CHUNKS + 8 {
        overflowed |= queue_input(&sessions, "a", "x".into(), "main").is_err();
    }
    assert!(overflowed);
    // Other commands still take the sessions lock and finish at once.
    assert!(sessions.lock().unwrap().get("b").unwrap().stream.lock().seq == 0);
    queue_input(&sessions, "b", "echo\n".into(), "main").unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    // Closing a PTY master can itself block on some hosts; clean up apart
    // from the assertions above.
    let leftover: Vec<_> = sessions.lock().unwrap().drain().collect();
    thread::spawn(move || {
        for (_, mut session) in leftover {
            let _ = session.child.kill();
            let _ = session.child.wait();
        }
    });
    drop(release);
}

#[cfg(unix)]
#[test]
fn an_exited_child_is_retired_exactly_once_with_its_code() {
    let sessions = Mutex::new(HashMap::from([(
        "s".to_string(),
        spawn_test_session("exit 3"),
    )]));
    assert_eq!(retire_exited_session(&sessions, "s"), Some(Some(3)));
    assert!(sessions.lock().unwrap().is_empty());
    assert_eq!(retire_exited_session(&sessions, "s"), None);
    assert_eq!(
        queue_input(&sessions, "s", "late".into(), "main").unwrap_err(),
        "Terminal session not found"
    );
}

/// The exit watcher closes the PTY of an exited child at most once, tolerates
/// a session that is already gone, and retirement still reports the code.
#[cfg(unix)]
#[test]
fn an_exited_session_whose_pty_was_closed_still_retires_with_its_code() {
    let sessions = Mutex::new(HashMap::from([(
        "s".to_string(),
        spawn_test_session("exit 3"),
    )]));
    // The watcher acts only after the child exited.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && !matches!(
            sessions
                .lock()
                .unwrap()
                .get_mut("s")
                .unwrap()
                .child
                .try_wait(),
            Ok(Some(_))
        )
    {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!release_exited_master(&sessions, "missing"));
    assert!(release_exited_master(&sessions, "s"));
    assert!(sessions.lock().unwrap().get("s").unwrap().master.is_none());
    assert!(!release_exited_master(&sessions, "s"), "closed only once");
    {
        let mut sessions = sessions.lock().unwrap();
        let session = sessions.get_mut("s").unwrap();
        assert_eq!(
            resize_master(session, 30, 100).unwrap_err(),
            "Terminal session has ended"
        );
    }
    assert_eq!(retire_exited_session(&sessions, "s"), Some(Some(3)));
    assert!(!release_exited_master(&sessions, "s"), "retired session");
}

/// Replies to the pseudoconsole's startup cursor query (`ESC [ 6 n`) as a
/// terminal does. The pseudoconsole holds the child until it is answered.
#[cfg(target_os = "windows")]
struct AnsweringReader<R> {
    inner: R,
    reply: mpsc::SyncSender<Vec<u8>>,
    seen: Vec<u8>,
    answered: bool,
}

#[cfg(target_os = "windows")]
impl<R: Read> Read for AnsweringReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if !self.answered {
            self.seen.extend_from_slice(&buf[..read]);
            if self.seen.windows(4).any(|window| window == b"\x1b[6n") {
                self.answered = true;
                let _ = self.reply.try_send(b"\x1b[1;1R".to_vec());
                self.seen.clear();
            } else {
                // Keep only what a query split across two reads needs.
                let keep = self.seen.len().saturating_sub(3);
                self.seen.drain(..keep);
            }
        }
        Ok(read)
    }
}

/// A ConPTY's output pipe ends only when the pseudoconsole closes. A Pi that
/// exits by itself must still close, retire and report its code.
#[cfg(target_os = "windows")]
#[test]
fn a_conpty_child_that_exits_by_itself_is_retired_with_its_code() {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut cmd = CommandBuilder::new("cmd");
    cmd.args(["/d", "/c", "exit 3"]);
    let child = pair.slave.spawn_command(cmd).expect("spawn");
    let job = own_windows_process_tree(child.process_id().expect("pid")).expect("job");
    let exit = ProcessExit::of(&*child).expect("process handle");
    let reader = pair.master.try_clone_reader().expect("reader");
    let input = spawn_input_writer(pair.master.take_writer().expect("writer"), spawn_thread)
        .expect("writer thread");
    let reader = AnsweringReader {
        inner: reader,
        reply: input.clone(),
        seen: Vec::new(),
        answered: false,
    };
    drop(pair.slave);
    let stream = Arc::new(TerminalStream::new(TerminalHistory::default()));
    let sessions = Arc::new(Mutex::new(HashMap::from([(
        "s".to_string(),
        TerminalSession {
            child,
            master: Some(pair.master),
            input,
            stream: Arc::clone(&stream),
            resize_owner: "main".to_string(),
            access: SessionAccess::new("main"),
            subscribers: HashMap::new(),
            rows: 24,
            cols: 80,
            _job: job,
        },
    )])));
    spawn_reader(reader, Arc::clone(&stream)).expect("reader thread");
    // Each step reached, so a stall names the step that did not happen.
    let steps = Arc::new(Mutex::new(Vec::<String>::new()));
    let step = |steps: &Arc<Mutex<Vec<String>>>, text: String| steps.lock().unwrap().push(text);
    let (watched, watch_steps) = (Arc::clone(&sessions), Arc::clone(&steps));
    spawn_exit_watcher(exit, move || {
        step(&watch_steps, "child exited".into());
        let released = release_exited_master(&watched, "s");
        step(&watch_steps, format!("pty closed: {released}"));
    })
    .expect("exit watcher");
    let (done, finished) = mpsc::channel();
    let (flushed, flush_steps) = (Arc::clone(&sessions), Arc::clone(&steps));
    thread::spawn(move || {
        while !next_output_batch(&stream).is_empty() {}
        step(&flush_steps, "output ended".into());
        let _ = done.send(retire_exited_session(&flushed, "s"));
    });
    let retired = finished.recv_timeout(Duration::from_secs(10));
    assert_eq!(
        retired,
        Ok(Some(Some(3))),
        "steps reached: {:?}",
        steps.lock().unwrap()
    );
    assert!(sessions.lock().unwrap().is_empty());
}

/// Stopping a session whose PTY the exit watcher already closed ends it once.
#[cfg(unix)]
#[test]
fn stopping_after_the_pty_was_closed_still_reaps_the_child() {
    let session = spawn_test_session("sleep 30");
    let pid = session.child.process_id().expect("pid");
    let sessions = Mutex::new(HashMap::from([("s".to_string(), session)]));
    assert!(release_exited_master(&sessions, "s"));
    stop_session(&sessions, "s", "main").unwrap();
    assert!(sessions.lock().unwrap().is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !process_reaped(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(process_reaped(pid), "the stopped child must be reaped");
}

fn bridge_info() -> crate::activity::ActivityInfo {
    crate::activity::ActivityInfo {
        port: 8790,
        token: "t".into(),
        extension_path: "/x/mesa-activity.ts".into(),
        goal_extension_path: "/x/mesa-goal.ts".into(),
        context_extension_path: "/x/mesa-context.ts".into(),
        browser_extension_path: "/x/mesa-browser.ts".into(),
        deep_research_extension_path: "/x/mesa-deep-research.ts".into(),
    }
}

fn argv(cmd: &CommandBuilder) -> Vec<String> {
    cmd.get_argv()
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn pi_never_starts_without_the_binary_write_guard() {
    let mut cmd = CommandBuilder::new("pi");
    let error = apply_bridge(&mut cmd, Err("no free port".into()), false).unwrap_err();
    assert!(error.contains("Pi was not started"), "{error}");
    assert_eq!(argv(&cmd), ["pi"]);
    let mut cmd = CommandBuilder::new("pi");
    assert!(apply_bridge(&mut cmd, Err("no free port".into()), true).is_err());
}

#[test]
fn the_bridge_loads_every_extension_and_research_only_for_a_run() {
    let mut cmd = CommandBuilder::new("pi");
    apply_bridge(&mut cmd, Ok(bridge_info()), false).unwrap();
    let args = argv(&cmd);
    assert!(args.contains(&"/x/mesa-activity.ts".to_string()));
    assert!(!args.contains(&"/x/mesa-deep-research.ts".to_string()));
    assert_eq!(
        cmd.get_env("MESA_ACTIVITY_TOKEN"),
        Some(std::ffi::OsStr::new("t"))
    );
    assert_eq!(cmd.get_env("MESA_DEEP_RESEARCH"), None);
    let mut cmd = CommandBuilder::new("pi");
    apply_bridge(&mut cmd, Ok(bridge_info()), true).unwrap();
    assert!(argv(&cmd).contains(&"/x/mesa-deep-research.ts".to_string()));
    assert_eq!(
        cmd.get_env("MESA_DEEP_RESEARCH"),
        Some(std::ffi::OsStr::new("1"))
    );
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
#[test]
fn stopping_a_session_returns_at_once_and_still_ends_a_hup_ignoring_child() {
    // `trap '' HUP` makes portable-pty's kill wait its full grace period.
    let session = spawn_test_session("trap '' HUP; exec sleep 30");
    let pid = session.child.process_id().expect("pid");
    let sessions = Mutex::new(HashMap::from([("s".to_string(), session)]));
    let started = Instant::now();
    stop_session(&sessions, "s", "main").unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "{:?}",
        started.elapsed()
    );
    assert!(sessions.lock().unwrap().is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!process_alive(pid), "the stopped child must not survive");
}

/// A child that counts `kill` calls and reports `exited` from `try_wait`.
#[derive(Clone, Debug)]
struct CountingChild {
    exited: Option<u32>,
    kills: Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingChild {
    fn new(exited: Option<u32>) -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
        let kills = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Self {
                exited,
                kills: Arc::clone(&kills),
            },
            kills,
        )
    }
}

impl portable_pty::ChildKiller for CountingChild {
    fn kill(&mut self) -> std::io::Result<()> {
        self.kills.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

impl portable_pty::Child for CountingChild {
    fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        Ok(self.exited.map(portable_pty::ExitStatus::with_exit_code))
    }
    fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
        Ok(portable_pty::ExitStatus::with_exit_code(
            self.exited.unwrap_or(0),
        ))
    }
    fn process_id(&self) -> Option<u32> {
        None
    }
    #[cfg(windows)]
    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        None
    }
}

/// An exited child may already be reaped (`has_running_session`), so its pid
/// can belong to another process: ending it must not signal that pid.
#[test]
fn an_exited_child_is_never_signalled_again() {
    let (child, kills) = CountingChild::new(Some(0));
    end_child(Box::new(child), ());
    assert_eq!(kills.load(std::sync::atomic::Ordering::SeqCst), 0);
    let (child, kills) = CountingChild::new(None);
    end_child(Box::new(child), ());
    assert_eq!(kills.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[cfg(unix)]
#[test]
fn shutdown_never_signals_an_exited_child() {
    let state = TerminalState::default();
    let mut session = spawn_test_session("sleep 30");
    let (exited, exited_kills) = CountingChild::new(Some(0));
    let mut real = std::mem::replace(&mut session.child, Box::new(exited));
    state
        .sessions
        .lock()
        .unwrap()
        .insert("done".into(), session);
    let mut session = spawn_test_session("sleep 30");
    let (running, running_kills) = CountingChild::new(None);
    let mut real_second = std::mem::replace(&mut session.child, Box::new(running));
    state
        .sessions
        .lock()
        .unwrap()
        .insert("live".into(), session);
    stop_all_sessions(&state);
    assert_eq!(exited_kills.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(running_kills.load(std::sync::atomic::Ordering::SeqCst), 1);
    for child in [&mut real, &mut real_second] {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn refuse_to_spawn(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    Err(std::io::Error::other("no threads left"))
}

#[test]
fn a_writer_thread_that_cannot_start_fails_the_start() {
    assert!(spawn_input_writer(Vec::<u8>::new(), refuse_to_spawn).is_err());
}

/// True once `pid` is neither running nor a zombie (`ps` lists both).
#[cfg(unix)]
fn process_reaped(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| !status.success())
}

/// Spawns a child that ignores SIGHUP and waits until `sleep` holds its pid.
#[cfg(unix)]
fn spawn_hup_ignoring_session() -> (TerminalSession, u32) {
    let session = spawn_test_session("trap '' HUP; exec sleep 30");
    let pid = session.child.process_id().expect("pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    let running_sleep = || {
        std::process::Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("sleep"))
    };
    while !running_sleep() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(running_sleep(), "the test child never reached sleep");
    (session, pid)
}

#[cfg(unix)]
#[test]
fn a_hup_ignoring_child_is_killed_and_reaped_when_no_reaper_thread_starts() {
    let (session, pid) = spawn_hup_ignoring_session();
    end_child_in_background(session.child, session.master, refuse_to_spawn);
    assert!(process_reaped(pid), "the child must be dead and reaped");
}

#[cfg(unix)]
#[test]
fn an_unregistered_child_is_killed_and_reaped_off_the_calling_thread() {
    let (session, pid) = spawn_hup_ignoring_session();
    let started = Instant::now();
    end_child_in_background(session.child, (), spawn_thread);
    assert!(started.elapsed() < Duration::from_millis(100));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !process_reaped(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(process_reaped(pid), "the child must be dead and reaped");
    drop(session.master);
}

#[cfg(unix)]
#[test]
fn stopping_needs_the_session_grant() {
    let sessions = Mutex::new(HashMap::from([(
        "s".to_string(),
        spawn_test_session("sleep 30"),
    )]));
    assert!(stop_session(&sessions, "s", "doc-1").is_err());
    assert_eq!(sessions.lock().unwrap().len(), 1);
    assert!(stop_session(&sessions, "missing", "doc-1").is_ok());
    stop_session(&sessions, "s", "main").unwrap();
}

/// Update restarts refuse while Pi runs (`updater::updater_restart`).
#[cfg(unix)]
#[test]
fn a_running_pi_session_blocks_an_update_restart_and_an_exited_one_does_not() {
    let state = TerminalState::default();
    assert!(!has_running_session(&state), "no session");
    state
        .sessions
        .lock()
        .unwrap()
        .insert("done".into(), spawn_test_session("exit 0"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while has_running_session(&state) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !has_running_session(&state),
        "an exited child is not running"
    );
    state
        .sessions
        .lock()
        .unwrap()
        .insert("live".into(), spawn_test_session("sleep 30"));
    assert!(has_running_session(&state));
    stop_all_sessions(&state);
    assert!(!has_running_session(&state));
}

#[test]
fn an_unreadable_session_table_counts_as_running() {
    let state = std::sync::Arc::new(TerminalState::default());
    let poisoner = state.clone();
    let _ = thread::spawn(move || {
        let _guard = poisoner.sessions.lock().unwrap();
        panic!("poison the sessions lock");
    })
    .join();
    assert!(has_running_session(&state));
}
