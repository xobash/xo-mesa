fn identity_test_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mesa-identity-{label}-{}-{}",
        std::process::id(),
        sync_core::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn identity_recovers_interruption_at_every_publication_boundary() {
    for stop in 1..=3 {
        let dir = identity_test_dir(&format!("crash-{stop}"));
        assert!(load_identity(&dir, Some(stop)).is_err());
        let published = dir.join("identity.json");
        let before = if published.exists() {
            Some(std::fs::read(&published).unwrap())
        } else {
            None
        };
        let recovered = load_identity(&dir, None).unwrap();
        sync_server_config(&recovered).unwrap();
        let reopened = load_identity(&dir, None).unwrap();
        assert_eq!(recovered.fingerprint, reopened.fingerprint);
        if let Some(before) = before {
            assert_eq!(before, std::fs::read(&published).unwrap());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn identity_recovers_with_a_new_nested_configuration_directory() {
    let root = identity_test_dir("new-parents");
    let dir = root
        .join("new-config")
        .join("new-app")
        .join("sync-identity");
    assert!(load_identity(&dir, Some(2)).is_err());
    let id = load_identity(&dir, None).unwrap();
    assert_eq!(
        load_identity(&dir, None).unwrap().fingerprint,
        id.fingerprint
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn identity_migrates_complete_legacy_pair_without_rotating() {
    let dir = identity_test_dir("migrate");
    protect_identity_directory(&dir).unwrap();
    let CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert_pem = cert.pem();
    let key_pem = signing_key.serialize_pem();
    std::fs::write(dir.join("cert.pem"), &cert_pem).unwrap();
    persist_identity_key(&dir.join("key.pem"), key_pem.as_bytes()).unwrap();
    let id = load_identity(&dir, None).unwrap();
    assert_eq!(id.cert_pem, cert_pem);
    assert_eq!(id.key_pem, key_pem);
    assert_eq!(id.fingerprint, crate::hex::sha256_hex(cert.der().as_ref()));
    assert_eq!(
        load_identity(&dir, None).unwrap().fingerprint,
        id.fingerprint
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn identity_recovers_legacy_certificate_only_and_preserves_original() {
    let dir = identity_test_dir("certificate-only");
    protect_identity_directory(&dir).unwrap();
    std::fs::write(dir.join("cert.pem"), "interrupted certificate").unwrap();
    let id = load_identity(&dir, None).unwrap();
    sync_server_config(&id).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("cert.pem")).unwrap(),
        "interrupted certificate"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn identity_never_rotates_key_only_or_corrupt_published_bundle() {
    let dir = identity_test_dir("invalid");
    protect_identity_directory(&dir).unwrap();
    persist_identity_key(&dir.join("key.pem"), b"retained key").unwrap();
    assert!(load_identity(&dir, None).is_err());
    assert!(!dir.join("identity.json").exists());
    assert_eq!(std::fs::read(dir.join("key.pem")).unwrap(), b"retained key");
    std::fs::remove_file(dir.join("key.pem")).unwrap();
    load_identity(&dir, None).unwrap();
    std::fs::write(dir.join("identity.json"), b"broken bundle").unwrap();
    assert!(load_identity(&dir, None).is_err());
    assert_eq!(
        std::fs::read(dir.join("identity.json")).unwrap(),
        b"broken bundle"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn identity_bundle_permissions_are_repaired_without_rotating() {
    let dir = identity_test_dir("bundle-permissions");
    let id = load_identity(&dir, None).unwrap();
    let bundle = dir.join("identity.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&bundle).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&bundle, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    #[cfg(windows)]
    assert!(std::process::Command::new("icacls.exe")
        .arg(&bundle)
        .args(["/grant", "*S-1-1-0:R", "/Q"])
        .status()
        .unwrap()
        .success());
    assert_eq!(
        load_identity(&dir, None).unwrap().fingerprint,
        id.fingerprint
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&bundle).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn identity_bundle_rejects_symlink_without_changing_target() {
    let dir = identity_test_dir("symlink");
    let outside = dir.join("outside");
    std::fs::write(&outside, b"retained").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("identity.json")).unwrap();
    assert!(load_identity(&dir, None).is_err());
    assert_eq!(std::fs::read(&outside).unwrap(), b"retained");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn identity_bundle_rejects_mismatched_legacy_pair() {
    let dir = identity_test_dir("mismatch");
    protect_identity_directory(&dir).unwrap();
    let first = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let second = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    std::fs::write(dir.join("cert.pem"), first.cert.pem()).unwrap();
    persist_identity_key(
        &dir.join("key.pem"),
        second.signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    assert!(load_identity(&dir, None).is_err());
    assert!(!dir.join("identity.json").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn private_directory_acl_does_not_require_audit_privilege() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, ImpersonateLoggedOnUser, RevertToSelf, DISABLE_MAX_PRIVILEGE,
        TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let dir = identity_test_dir("unprivileged-vault-state");
    let (mut original, mut restricted): (HANDLE, HANDLE) =
        (std::ptr::null_mut(), std::ptr::null_mut());
    // DISABLE_MAX_PRIVILEGE retains only SeChangeNotifyPrivilege, so neither
    // audit nor ownership privileges are available during protection.
    unsafe {
        assert_ne!(
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY,
                &mut original
            ),
            0
        );
        assert_ne!(
            CreateRestrictedToken(
                original,
                DISABLE_MAX_PRIVILEGE,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                &mut restricted,
            ),
            0
        );
        CloseHandle(original);
        assert_ne!(ImpersonateLoggedOnUser(restricted), 0);
    }
    let first = protect_private_directory(&dir, &["private.json"]);
    let second = protect_private_directory(&dir, &["private.json"]);
    unsafe {
        assert_ne!(RevertToSelf(), 0);
        CloseHandle(restricted);
    }
    first.unwrap();
    second.unwrap();
    let user = super::identity::private_acl::UserSid::current().unwrap();
    let summary = super::identity::private_acl::summary(&dir, &user).unwrap();
    assert!(
        super::identity::directory_is_private(&summary),
        "{summary:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn identity_acl_repairs_explicit_broad_key_access() {
    let dir = std::env::temp_dir().join(format!("mesa-identity-acl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    super::protect_identity_directory(&dir).unwrap();
    let key = dir.join("key.pem");
    super::persist_identity_key(&key, b"synthetic identity").unwrap();
    let user = super::identity::private_acl::UserSid::current().unwrap();
    let private = |path: &std::path::Path| {
        super::identity::file_is_private(
            &super::identity::private_acl::summary(path, &user).unwrap(),
        )
    };
    assert!(private(&key));
    // The test may use a system tool; production protection never spawns one.
    let status = std::process::Command::new("icacls.exe")
        .arg(&key)
        .args(["/grant", "*S-1-1-0:R", "/Q"])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!private(&key));
    super::protect_identity_directory(&dir).unwrap();
    assert!(private(&key));
    assert_eq!(std::fs::read(&key).unwrap(), b"synthetic identity");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn private_storage_protection_spawns_no_helper_process() {
    // AppLocker, WDAC or Constrained Language Mode can block helper processes;
    // vault open must not depend on any.
    let source = include_str!("sync_identity.rs");
    for forbidden in [
        "powershell",
        "icacls",
        "std::process::Command",
        "system_tool",
    ] {
        assert!(
            !source
                .to_ascii_lowercase()
                .contains(&forbidden.to_ascii_lowercase()),
            "sync_identity.rs must not use {forbidden}"
        );
    }
}

#[test]
fn private_acl_rules_require_one_protected_user_entry() {
    use super::identity::{
        directory_is_private, file_is_private, AceSummary, AclSummary, FULL_ACCESS,
        INHERIT_TO_CHILDREN,
    };
    let user = AceSummary {
        allow: true,
        current_user: true,
        mask: FULL_ACCESS,
        flags: INHERIT_TO_CHILDREN,
    };
    let private = AclSummary {
        protected: true,
        owner_is_user: true,
        aces: vec![user],
    };
    assert!(directory_is_private(&private));
    // Inheritance on, another owner, a second entry, partial access or
    // entries that do not reach children are all repaired.
    let everyone = AceSummary {
        current_user: false,
        mask: 0x0012_00A9,
        ..user
    };
    for broken in [
        AclSummary {
            protected: false,
            ..private.clone()
        },
        AclSummary {
            owner_is_user: false,
            ..private.clone()
        },
        AclSummary {
            aces: vec![user, everyone],
            ..private.clone()
        },
        AclSummary {
            aces: vec![AceSummary {
                mask: 0x0012_019F,
                ..user
            }],
            ..private.clone()
        },
        AclSummary {
            aces: vec![AceSummary { flags: 0, ..user }],
            ..private.clone()
        },
        AclSummary {
            aces: vec![],
            ..private.clone()
        },
    ] {
        assert!(!directory_is_private(&broken), "{broken:?}");
    }
    // Files inherit the user entry; any other grant or a deny entry is reset.
    let inherited = AclSummary {
        protected: false,
        owner_is_user: true,
        aces: vec![AceSummary {
            flags: 0x10,
            ..user
        }],
    };
    assert!(file_is_private(&inherited));
    assert!(!file_is_private(&AclSummary {
        aces: vec![user, everyone],
        ..inherited.clone()
    }));
    assert!(!file_is_private(&AclSummary {
        aces: vec![AceSummary {
            allow: false,
            ..user
        }],
        ..inherited.clone()
    }));
    assert!(!file_is_private(&AclSummary {
        aces: vec![],
        ..inherited
    }));
}

#[cfg(unix)]
#[test]
fn identity_permissions_are_private_and_repaired() {
    use std::os::unix::fs::PermissionsExt;
    let dir =
        std::env::temp_dir().join(format!("mesa-identity-permissions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    super::protect_identity_directory(&dir).unwrap();
    let key = dir.join("key.pem");
    super::persist_identity_key(&key, b"synthetic identity").unwrap();
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    super::protect_identity_directory(&dir).unwrap();
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::remove_dir_all(dir).unwrap();
}

use super::*;
use std::sync::atomic::AtomicUsize;

async fn proof_server(
    key: &'static str,
) -> (
    String,
    String,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let identity = Identity {
        cert_pem: cert.pem(),
        key_pem: signing_key.serialize_pem(),
        fingerprint: crate::hex::sha256_hex(cert.der().as_ref()),
    };
    let fingerprint = identity.fingerprint.clone();
    let acceptor = TlsAcceptor::from(sync_server_config(&identity).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
    let transfers = Arc::new(AtomicUsize::new(0));
    let counts = transfers.clone();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            let identity = identity.clone();
            let counts = counts.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |req: HyperRequest<Incoming>| {
                    let identity = identity.clone();
                    let counts = counts.clone();
                    async move {
                        let path = req.uri().path();
                        let body = if path == "/sync/identity" {
                            let (message, challenge) =
                                parse_identity_request(req.uri().query().unwrap()).unwrap();
                            serde_json::to_string(
                                &make_identity_proof(
                                    key,
                                    &message,
                                    &challenge,
                                    &identity.fingerprint,
                                )
                                .unwrap(),
                            )
                            .unwrap()
                        } else if path == "/sync/manifest" {
                            "{\"journalVersion\":2,\"syncProtocolVersion\":3,\"files\":[]}"
                                .to_string()
                        } else {
                            if req.method() == HyperMethod::PUT {
                                counts.fetch_add(1, Ordering::SeqCst);
                            }
                            "ok".to_string()
                        };
                        Ok::<_, std::convert::Infallible>(HyperResponse::new(Full::new(
                            Bytes::from(body),
                        )))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });
    (base, fingerprint, transfers, task)
}

#[tokio::test]
async fn unknown_key_refuses_peer_before_any_transfer() {
    let (base, _, transfers, task) = proof_server("peer-key").await;
    let result = establish_sync_credential(&base, "local-key", None).await;
    assert!(result
        .err()
        .unwrap()
        .contains("Peer does not know this sync key"));
    assert_eq!(transfers.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn proved_peer_can_fetch_manifest_and_wrong_pin_is_refused() {
    let (base, fingerprint, transfers, task) = proof_server("shared-key").await;
    let (client, credential, observed) = establish_sync_credential(&base, "shared-key", None)
        .await
        .unwrap();
    assert_eq!(observed, fingerprint);
    assert!(fetch_manifest_with(&client, &base, &credential)
        .await
        .unwrap()
        .files
        .is_empty());
    let wrong_pin = establish_sync_credential(&base, "shared-key", Some("0".repeat(64)))
        .await
        .err()
        .unwrap();
    assert!(wrong_pin.contains("security certificate changed"));
    assert_eq!(transfers.load(Ordering::SeqCst), 0);
    task.abort();
}

#[test]
fn pake_proof_is_session_nonce_and_certificate_bound() {
    let challenge = [7u8; 32];
    let fingerprint = "a".repeat(64);
    let (client, outbound) = Spake2::<Ed25519Group>::start_a(
        &Password::new(b"shared"),
        &PakeIdentity::new(b"mesa-sync-client-v3"),
        &PakeIdentity::new(b"mesa-sync-server-v3"),
    );
    let proof = make_identity_proof("shared", &outbound, &challenge, &fingerprint).unwrap();
    let reply: Vec<u8> = (0..33)
        .map(|i| u8::from_str_radix(&proof.message[i * 2..i * 2 + 2], 16).unwrap())
        .collect();
    let session = hex_bytes(&client.finish(&reply).unwrap());
    assert!(verify_server_proof(
        &session,
        &challenge,
        &fingerprint,
        &crate::hex::decode_exact::<32>(&proof.proof).unwrap()
    ));
    assert!(!verify_server_proof(
        "shared",
        &challenge,
        &fingerprint,
        &crate::hex::decode_exact::<32>(&proof.proof).unwrap()
    ));
    assert!(!verify_server_proof(
        &session,
        &[8u8; 32],
        &fingerprint,
        &crate::hex::decode_exact::<32>(&proof.proof).unwrap()
    ));
    assert!(!verify_server_proof(
        &session,
        &challenge,
        &"b".repeat(64),
        &crate::hex::decode_exact::<32>(&proof.proof).unwrap()
    ));
    let (other, _) = Spake2::<Ed25519Group>::start_a(
        &Password::new(b"shared"),
        &PakeIdentity::new(b"mesa-sync-client-v3"),
        &PakeIdentity::new(b"mesa-sync-server-v3"),
    );
    let other_session = hex_bytes(&other.finish(&reply).unwrap());
    assert!(!verify_server_proof(
        &other_session,
        &challenge,
        &fingerprint,
        &crate::hex::decode_exact::<32>(&proof.proof).unwrap()
    ));
}

#[test]
fn hmac_matches_rfc_4231_case_2() {
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"Jefe");
    assert_eq!(
        hex_bytes(hmac::sign(&key, b"what do ya want for nothing?").as_ref()),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[test]
fn identity_proof_requires_key_challenge_and_certificate() {
    let challenge = [7u8; 32];
    let proof = server_proof("correct-key", &challenge, &"a".repeat(64));
    assert!(verify_server_proof(
        "correct-key",
        &challenge,
        &"a".repeat(64),
        proof.as_ref()
    ));
    assert!(!verify_server_proof(
        "wrong-key",
        &challenge,
        &"a".repeat(64),
        proof.as_ref()
    ));
    assert!(!verify_server_proof(
        "correct-key",
        &[8u8; 32],
        &"a".repeat(64),
        proof.as_ref()
    ));
    assert!(!verify_server_proof(
        "correct-key",
        &challenge,
        &"b".repeat(64),
        proof.as_ref()
    ));
}

#[test]
fn first_contact_credential_is_certificate_bound() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let credential = scoped_sync_credential("shared-key", &a);
    assert_eq!(
        credential,
        "ac654ee552735fed477f1871b9e9d0cfbcec7e44267f4a640d9ab94e359c43c8"
    );
    assert_ne!(credential, scoped_sync_credential("shared-key", &b));
    assert_ne!(credential, "shared-key");
    assert_eq!(
        scoped_sync_credential(&"0123456789abcdef".repeat(4), &a),
        "7f7eb47de4883660fabc22d30deda7a71d5dcaf433e8997f79dde376ca90efb5"
    );
}

#[tokio::test]
async fn journal_fetch_errors_fail_closed_over_http() {
    let client = reqwest::Client::new();
    for status in [404, 405, 501, 401, 503, 200] {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let address = server.server_addr().to_ip().unwrap();
        let handle = std::thread::spawn(move || {
            server
                .recv()
                .unwrap()
                .respond(
                    tiny_http::Response::from_string("invalid journal").with_status_code(status),
                )
                .unwrap();
        });
        let result = fetch_journal_with(&client, &format!("http://{address}"), "test-key").await;
        assert!(result.is_err(), "status {status}");
        handle.join().unwrap();
    }
}

#[test]
fn manifest_requires_journal_version() {
    assert!(serde_json::from_str::<ManifestBody>(r#"{"files":[]}"#).is_err());
    let current: ManifestBody =
        serde_json::from_str(r#"{"files":[],"journalVersion":2,"syncProtocolVersion":3}"#).unwrap();
    assert_eq!(current.journal_version, sync_core::JOURNAL_VERSION);
}

#[tokio::test]
async fn journal_receive_accepts_more_than_old_one_mib_limit() {
    let mut bytes =
        br#"{"version":2,"device":"peer","next_sequence":1,"operations":[],"known":[]}"#.to_vec();
    bytes.extend(std::iter::repeat_n(b' ', 1024 * 1024 + 1));
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let handle = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(tiny_http::Response::from_data(bytes))
            .unwrap();
    });
    let result = fetch_journal_with(
        &reqwest::Client::new(),
        &format!("http://{address}"),
        "test-key",
    )
    .await
    .unwrap();
    assert_eq!(result.device, "peer");
    handle.join().unwrap();
}

#[test]
fn transfer_reader_requires_explicit_eof_and_preserves_order() {
    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    sender
        .blocking_send(TransferChunk::Data(b"abc".to_vec()))
        .unwrap();
    sender
        .blocking_send(TransferChunk::Data(b"def".to_vec()))
        .unwrap();
    sender.blocking_send(TransferChunk::End).unwrap();
    drop(sender);
    let mut reader = TransferReader {
        receiver,
        current: std::io::Cursor::new(Vec::new()),
        finished: false,
    };
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"abcdef");
    assert_eq!(reader.read(&mut [0u8; 1]).unwrap(), 0);
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    sender
        .blocking_send(TransferChunk::Data(b"partial".to_vec()))
        .unwrap();
    drop(sender);
    let mut reader = TransferReader {
        receiver,
        current: std::io::Cursor::new(Vec::new()),
        finished: false,
    };
    assert_eq!(
        reader.read_to_end(&mut Vec::new()).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn upload_hashes_and_rewinds_same_handle_and_rejects_oversize() {
    let path = std::env::temp_dir().join(format!(
        "mesa-upload-{}-{}",
        std::process::id(),
        sync_core::now_ms()
    ));
    let bytes = vec![123u8; 170_003];
    std::fs::write(&path, &bytes).unwrap();
    let (mut file, size, hash) = open_upload(&path).unwrap();
    assert_eq!(size, bytes.len() as u64);
    assert_eq!(hash, crate::hex::sha256_hex(&bytes));
    let mut actual = Vec::new();
    file.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
    drop(file);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(MAX_PUT_BYTES as u64 + 1).unwrap();
    drop(file);
    assert_eq!(
        open_upload(&path).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn upload_streams_same_open_file_over_real_http() {
    let path = std::env::temp_dir().join(format!(
        "mesa-http-upload-{}-{}",
        std::process::id(),
        sync_core::now_ms()
    ));
    let bytes: Vec<_> = (0..192 * 1024 + 17).map(|n| (n % 251) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let (file, size, hash) = open_upload(&path).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let expected_hash = hash.clone();
    let handle = std::thread::spawn(move || {
        let mut request = server.recv().unwrap();
        assert_eq!(request.method(), &tiny_http::Method::Put);
        assert_eq!(request.body_length(), Some(bytes.len()));
        assert!(request.url().ends_with(&format!("hash={expected_hash}")));
        let mut received = Vec::new();
        request.as_reader().read_to_end(&mut received).unwrap();
        assert_eq!(received, bytes);
        request
            .respond(tiny_http::Response::from_string("ok"))
            .unwrap();
    });
    let response = reqwest::Client::new()
        .put(format!("http://{address}/sync/file"))
        .query(&[("rel", "file.bin"), ("hash", hash.as_str())])
        .header(reqwest::header::CONTENT_LENGTH, size)
        .body(reqwest::Body::from(tokio::fs::File::from_std(file)))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    handle.join().unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn receive_response_streams_and_verifies_real_http_body() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let bytes = vec![77u8; 192 * 1024 + 17];
    let expected_hash = crate::hex::sha256_hex(&bytes);
    let expected_size = bytes.len() as u64;
    let handle = std::thread::spawn(move || {
        let request = server.recv().unwrap();
        request
            .respond(tiny_http::Response::from_data(bytes))
            .unwrap();
    });
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{address}/file"))
        .send()
        .await
        .unwrap();
    let target = std::env::temp_dir().join(format!(
        "mesa-http-receive-{}-{}",
        std::process::id(),
        sync_core::now_ms()
    ));
    let stage = receive_response(
        response,
        target.clone(),
        #[cfg(unix)]
        None,
        expected_size,
        expected_hash.clone(),
    )
    .await
    .unwrap();
    assert!(!target.exists());
    let commit_target = target.clone();
    tokio::task::spawn_blocking(move || stage.commit(&commit_target).unwrap())
        .await
        .unwrap();
    assert_eq!(
        sync_core::hash_file_streaming(&target).unwrap(),
        (expected_size, expected_hash)
    );
    std::fs::remove_file(target).unwrap();
    handle.join().unwrap();
}

fn line(msg: &str) -> SyncLogLine {
    SyncLogLine {
        ts: 0,
        level: "info".to_string(),
        msg: msg.to_string(),
    }
}

// The whole point on Windows: a full-vault sync stages thousands of console
// lines but the flusher drains them as ONE `sync://log` array event per
// window instead of one eval + forced repaint per file. The reduction is a
// property of the file count, not the OS notify backend, so it is pinned
// here rather than by a live event count. Mirrors `vaultwatch.rs`'s
// `git_storm_collapses_to_one_send`.
#[test]
fn storm_of_log_lines_drains_as_one_ordered_batch() {
    let mut outbox = SyncOutbox::new();
    for i in 0..3301 {
        outbox.logs.push(line(&format!("received file-{i}.md")));
    }
    assert!(outbox.has_pending());
    let (logs, progress) = outbox.drain();
    // 3,301 events → 1 batch.
    assert_eq!(logs.len(), 3301);
    assert_eq!(logs[0].msg, "received file-0.md");
    assert_eq!(logs[3300].msg, "received file-3300.md");
    assert!(progress.is_none());
    // Fully drained: nothing left to emit, no lines dropped.
    assert!(!outbox.has_pending());
    assert!(outbox.logs.is_empty());
}

// Progress is a bar + current-file label, so only the newest value matters;
// every intermediate update collapses to the latest within a window.
#[test]
fn progress_collapses_to_latest_within_a_window() {
    let mut outbox = SyncOutbox::new();
    for done in 1..=500usize {
        outbox.progress =
            Some(serde_json::json!({ "phase": "transfer", "done": done, "total": 500, "rel": "" }));
    }
    let (logs, progress) = outbox.drain();
    assert!(logs.is_empty());
    let progress = progress.expect("latest progress survives");
    assert_eq!(progress["done"], 500);
    assert_eq!(progress["phase"], "transfer");
}

// `flush_now` (set by `flush_sync_events` at sync end) is cleared by a drain,
// so it forces exactly one immediate emit and never leaves the flusher
// spinning.
#[test]
fn drain_clears_the_immediate_flush_request() {
    let mut outbox = SyncOutbox::new();
    outbox.flush_now = true;
    assert!(!outbox.has_pending()); // a bare flush request has nothing staged
    let (logs, progress) = outbox.drain();
    assert!(logs.is_empty());
    assert!(progress.is_none());
    assert!(!outbox.flush_now);
}

// The batched array element must serialize to the exact `{ ts, level, msg }`
// shape `SyncLogEntry` in `src/lib/sync.ts` (and `appendSyncLog`) expect —
// the only wire-shape change is object → array, not the object itself.
#[test]
fn log_line_matches_frontend_entry_shape() {
    let value = serde_json::to_value(SyncLogLine {
        ts: 1234,
        level: "warn".to_string(),
        msg: "hello".to_string(),
    })
    .unwrap();
    assert_eq!(
        value,
        serde_json::json!({ "ts": 1234, "level": "warn", "msg": "hello" })
    );
}

#[test]
fn sync_responses_do_not_opt_into_browser_cross_origin_access() {
    let response = hyper_response(StatusCode::OK, "ok");
    for header in [
        "access-control-allow-origin",
        "access-control-allow-methods",
        "access-control-allow-headers",
        "access-control-allow-private-network",
    ] {
        assert!(
            response.headers().get(header).is_none(),
            "unexpected {header}"
        );
    }
}

#[test]
fn sync_run_guard_rejects_overlap_and_releases_after_drop() {
    let first = SyncRunGuard::acquire().expect("first run acquires the guard");
    assert!(SyncRunGuard::acquire().is_err());
    drop(first);
    assert!(SyncRunGuard::acquire().is_ok());
}

#[test]
fn cancel_without_a_run_is_ignored_and_a_finished_run_leaves_no_cancel() {
    let flags = RunFlags::new();
    assert!(!flags.request_cancel());
    assert!(
        !flags.cancelled(),
        "a later identity or manifest probe must not see a cancel"
    );
    assert!(flags.acquire());
    assert!(flags.request_cancel());
    assert!(flags.cancelled());
    flags.release();
    assert!(!flags.cancelled());
}

#[tokio::test]
async fn cancel_sent_while_a_run_waits_for_vault_access_is_kept() {
    let flags = std::sync::Arc::new(RunFlags::new());
    let access = std::sync::Arc::new(tokio::sync::RwLock::new(()));
    let held = access.clone().write_owned().await;
    assert!(flags.acquire());
    let waiting = {
        let (flags, access) = (flags.clone(), access.clone());
        tokio::spawn(async move {
            let _access = access.read().await;
            flags.cancelled()
        })
    };
    tokio::task::yield_now().await;
    assert!(flags.request_cancel());
    drop(held);
    assert!(
        waiting.await.unwrap(),
        "the run sees the cancel once access is granted"
    );
    flags.release();
}

#[test]
fn retry_filter_admits_only_named_failed_paths() {
    assert!(retry_allows(None, "a.md"));
    let retry = std::collections::HashSet::from(["a.md".to_string(), "nested/b.pdf".to_string()]);
    assert!(retry_allows(Some(&retry), "a.md"));
    assert!(retry_allows(Some(&retry), "nested/b.pdf"));
    assert!(!retry_allows(Some(&retry), "other.md"));
}

async fn bounded_test_server(header_timeout: Duration) -> (std::net::SocketAddr, Arc<PeerSlots>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let slots = Arc::new(PeerSlots::default());
    let accept_slots = slots.clone();
    tokio::spawn(async move {
        loop {
            let (stream, peer) = listener.accept().await.unwrap();
            let Some(slot) = PeerSlots::acquire(&accept_slots, peer.ip()) else {
                continue;
            };
            tokio::spawn(async move {
                let _slot = slot;
                let service = service_fn(|req: HyperRequest<Incoming>| async move {
                    // Mirrors the identity route: hostile query bytes get 400.
                    let status = match req.uri().query().map(parse_identity_request) {
                        Some(None) => StatusCode::BAD_REQUEST,
                        _ => StatusCode::OK,
                    };
                    Ok::<_, hyper::Error>(hyper_response(status, "x"))
                });
                serve_bounded(TokioIo::new(stream), service, header_timeout).await;
            });
        }
    });
    (addr, slots)
}

async fn raw_exchange(addr: std::net::SocketAddr, request: &[u8]) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request).await.unwrap();
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        let mut buffer = [0u8; 256];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    response.extend_from_slice(&buffer[..n]);
                    if response.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
    })
    .await;
    response
}

#[tokio::test]
async fn stalled_connections_are_closed_and_real_clients_still_served() {
    use tokio::io::AsyncReadExt;
    let (addr, _slots) = bounded_test_server(Duration::from_millis(300)).await;
    let mut stalled = Vec::new();
    for _ in 0..PEER_CONNECTION_LIMIT {
        stalled.push(tokio::net::TcpStream::connect(addr).await.unwrap());
    }
    // Connections that send no request headers are closed by the server.
    for stream in &mut stalled {
        let mut byte = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut byte))
            .await
            .expect("server must close a silent connection");
        assert!(matches!(closed, Ok(0) | Err(_)));
    }
    let reply = raw_exchange(
        addr,
        b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(reply.starts_with(b"HTTP/1.1 200"), "{reply:?}");
}

async fn auth_test_server(credential: &'static str) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let limiter = Arc::new(AuthLimiter::default());
    tokio::spawn(async move {
        loop {
            let (stream, peer) = listener.accept().await.unwrap();
            let limiter = limiter.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: HyperRequest<Incoming>| {
                    let limiter = limiter.clone();
                    async move {
                        Ok::<_, hyper::Error>(
                            match authenticate_request(&req, peer.ip(), &limiter, credential) {
                                Ok(()) => hyper_response(StatusCode::OK, "ok"),
                                Err(status) => rejection(status),
                            },
                        )
                    }
                });
                // A long header timeout: only the response may end the connection.
                serve_bounded(TokioIo::new(stream), service, Duration::from_secs(60)).await;
            });
        }
    });
    addr
}

/// Reads one response with a Content-Length body, leaving later bytes unread.
async fn read_response(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut response = Vec::new();
    let mut byte = [0u8; 1];
    let body_length = loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut byte))
            .await
            .expect("response arrives")
            .unwrap();
        assert!(n > 0, "connection closed before a response");
        response.push(byte[0]);
        if response.ends_with(b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&response).to_ascii_lowercase();
            break head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map(|value| value.trim().parse::<usize>().unwrap())
                .unwrap_or(0);
        }
    };
    let mut body = vec![0u8; body_length];
    stream.read_exact(&mut body).await.unwrap();
    response.extend_from_slice(&body);
    response
}

#[tokio::test]
async fn unauthenticated_keep_alive_connections_close_after_the_rejection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = auth_test_server("credential").await;
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /sync/manifest HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let reply = read_response(&mut stream).await;
    assert!(reply.starts_with(b"HTTP/1.1 401"), "{reply:?}");
    assert!(String::from_utf8_lossy(&reply)
        .to_ascii_lowercase()
        .contains("connection: close"));
    // The server ends the connection instead of waiting for another request.
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest))
        .await
        .expect("server must close an unauthenticated keep-alive connection");
    assert!(rest.is_empty());

    // An authenticated client keeps its connection for further requests.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    for _ in 0..2 {
        stream
            .write_all(b"GET /sync/manifest HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer credential\r\n\r\n")
            .await
            .unwrap();
        let reply = read_response(&mut stream).await;
        assert!(reply.starts_with(b"HTTP/1.1 200"), "{reply:?}");
    }
}

type JournalStep = Box<
    dyn FnOnce(PathBuf) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send,
>;

/// Runs `step` on a one-thread runtime while the journal lock is held. A step
/// that blocks the runtime thread starves the ticker task until the lock is
/// released; a step on the blocking pool lets it tick.
fn runtime_ticks_while_journal_is_locked(label: &str, step: JournalStep) -> bool {
    let dir = identity_test_dir(label);
    let held = sync_core::journal_guard().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let root = dir.clone();
    let runner = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let ticker = tokio::spawn(async move {
                loop {
                    let _ = tx.send(());
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            step(root).await;
            ticker.abort();
        });
    });
    let ticked = rx.recv_timeout(Duration::from_secs(2)).is_ok();
    drop(held);
    runner.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    ticked
}

#[test]
fn sync_journal_steps_leave_the_async_runtime_free() {
    let common = vec![sync_core::JournalEntry {
        rel: "note.md".into(),
        size: 4,
        hash: crate::hex::sha256_hex(b"note"),
    }];
    let steps: Vec<(&str, JournalStep)> = vec![
        (
            "bind",
            Box::new(|root| {
                Box::pin(async move {
                    bind_peer_journal(root, "fingerprint".into(), "device".into())
                        .await
                        .unwrap();
                })
            }),
        ),
        (
            "save-base",
            Box::new(move |root| {
                Box::pin(async move {
                    store_peer_base(root, "fingerprint".into(), common)
                        .await
                        .unwrap();
                })
            }),
        ),
        (
            "load-base",
            Box::new(|root| {
                Box::pin(async move {
                    load_peer_base(root, "fingerprint".into()).await.unwrap();
                })
            }),
        ),
    ];
    for (label, step) in steps {
        assert!(
            runtime_ticks_while_journal_is_locked(label, step),
            "{label} blocked the async runtime thread"
        );
    }
}

#[tokio::test]
async fn one_address_cannot_take_every_connection_slot() {
    let (addr, slots) = bounded_test_server(Duration::from_secs(5)).await;
    let mut held = Vec::new();
    for _ in 0..PEER_CONNECTION_LIMIT + 3 {
        held.push(tokio::net::TcpStream::connect(addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let counts = slots.0.lock().unwrap();
    assert_eq!(counts.values().copied().max(), Some(PEER_CONNECTION_LIMIT));
}

#[tokio::test]
async fn non_ascii_identity_query_gets_400_and_server_keeps_serving() {
    let (addr, _slots) = bounded_test_server(Duration::from_secs(5)).await;
    let mut request = b"GET /sync/identity?pake=a".to_vec();
    request.extend_from_slice("€".as_bytes());
    request.extend_from_slice("0".repeat(62).as_bytes());
    request.extend_from_slice(
        format!(
            "&nonce={} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            "0".repeat(64)
        )
        .as_bytes(),
    );
    let reply = raw_exchange(addr, &request).await;
    assert!(
        reply.starts_with(b"HTTP/1.1 400"),
        "{:?}",
        String::from_utf8_lossy(&reply)
    );
    let ok = raw_exchange(
        addr,
        b"GET /x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(ok.starts_with(b"HTTP/1.1 200"));
}

#[tokio::test]
async fn oversize_response_is_rejected_without_buffering_past_the_cap() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let handle = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(tiny_http::Response::from_data(vec![b' '; 3 * 1024 * 1024]))
            .unwrap();
    });
    let response = reqwest::get(format!("http://{address}")).await.unwrap();
    let error = read_capped(response, 1024 * 1024, "Peer manifest")
        .await
        .unwrap_err();
    assert_eq!(error, "Peer manifest exceeds the 1 MiB exchange limit");
    // The runtime must stay free to close the abandoned socket, or the sender
    // blocks on its unread data.
    let _ = tokio::task::spawn_blocking(move || handle.join()).await;
}

#[tokio::test]
async fn chunked_manifest_without_length_stops_at_stream_cap() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let sender = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = [0; 1024];
        let count = socket.read(&mut request).unwrap();
        assert!(count > 0, "test client must send a request");
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        for _ in 0..3 {
            if socket
                .write_all(b"400\r\n")
                .and_then(|_| socket.write_all(&[b' '; 1024]))
                .and_then(|_| socket.write_all(b"\r\n"))
                .is_err()
            {
                return;
            }
        }
        let _ = socket.write_all(b"0\r\n\r\n");
    });
    let response = reqwest::get(format!("http://{addr}")).await.unwrap();
    assert!(response.content_length().is_none());
    assert!(read_capped(response, 1024, "Peer manifest")
        .await
        .unwrap_err()
        .contains("exchange limit"));
    tokio::task::spawn_blocking(move || sender.join().unwrap())
        .await
        .unwrap();
}
#[test]
fn older_peer_manifest_listing_shell_files_still_syncs() {
    let entry = |rel: &str| ManifestEntry {
        rel: rel.into(),
        size: 7,
        hash: "a".repeat(64),
    };
    let mut files = vec![
        entry("note.md"),
        entry("desktop.ini"),
        entry("Photos/Thumbs.db"),
        entry("$RECYCLE.BIN/S-1-5-21/old.md"),
    ];
    // Before: one shell entry refused the whole manifest and stopped sync.
    assert!(validate_remote_manifest(&files).is_err());
    accept_remote_manifest(&mut files).unwrap();
    let rels: Vec<_> = files.iter().map(|file| file.rel.as_str()).collect();
    assert_eq!(rels, ["note.md"]);
    // Hidden and traversal paths are still refused, never silently dropped.
    for rel in [".git/desktop.ini", "../desktop.ini"] {
        assert!(
            accept_remote_manifest(&mut vec![entry(rel)]).is_err(),
            "{rel}"
        );
    }
}

#[test]
fn remote_manifest_rejects_invalid_fields_duplicates_and_count() {
    let entry = ManifestEntry {
        rel: "note.md".into(),
        size: 7,
        hash: "a".repeat(64),
    };
    assert!(validate_remote_manifest(std::slice::from_ref(&entry)).is_ok());
    assert!(validate_remote_manifest(&[entry.clone(), entry.clone()]).is_err());
    for rel in [
        "../outside".into(),
        ".hidden/note.md".into(),
        "x".repeat(MAX_MANIFEST_REL_BYTES + 1),
    ] {
        let mut bad = entry.clone();
        bad.rel = rel;
        assert!(validate_remote_manifest(&[bad]).is_err());
    }
    for hash in ["a".repeat(65), "g".repeat(64), "A".repeat(64)] {
        let mut bad = entry.clone();
        bad.hash = hash;
        assert!(validate_remote_manifest(&[bad]).is_err());
    }
    assert!(validate_remote_manifest(&vec![entry; MAX_MANIFEST_FILES + 1]).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn private_directory_clears_inherited_acl_grants_before_storage() {
    let dir = identity_test_dir("private-acl");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new("chmod")
        .args([
            "+a",
            "everyone allow read,search,file_inherit,directory_inherit"
        ])
        .arg(&dir)
        .status()
        .unwrap()
        .success());
    std::fs::write(dir.join("private.json"), b"synthetic").unwrap();
    protect_private_directory(&dir, &["private.json"]).unwrap();
    for path in [&dir, &dir.join("private.json")] {
        let listing = std::process::Command::new("ls")
            .arg("-lde")
            .arg(path)
            .output()
            .unwrap();
        assert!(listing.status.success());
        assert!(!String::from_utf8_lossy(&listing.stdout).contains("everyone allow"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hot_private_directory_is_protected_once_until_it_disappears() {
    let dir = identity_test_dir("protect-once");
    let protected = Default::default();
    let calls = std::cell::Cell::new(0);
    let count = |_: &std::path::Path, _: &[&str]| {
        calls.set(calls.get() + 1);
        Ok(())
    };
    for _ in 0..100 {
        super::identity::protect_once_with(&protected, &dir, &["b.json", "a.json"], count).unwrap();
    }
    assert_eq!(calls.get(), 1);
    // A different file list is a separate protection contract.
    super::identity::protect_once_with(&protected, &dir, &["a.json"], count).unwrap();
    assert_eq!(calls.get(), 2);
    // A failed protection is not remembered.
    let other = dir.join("nested");
    std::fs::create_dir_all(&other).unwrap();
    let failed = super::identity::protect_once_with(&protected, &other, &["a.json"], |_, _| {
        Err("denied".into())
    });
    assert!(failed.is_err());
    super::identity::protect_once_with(&protected, &other, &["a.json"], count).unwrap();
    assert_eq!(calls.get(), 3);
    // A removed directory is protected again when it is next used.
    std::fs::remove_dir_all(&dir).unwrap();
    super::identity::protect_once_with(&protected, &dir, &["a.json", "b.json"], |path, _| {
        std::fs::create_dir_all(path).unwrap();
        calls.set(calls.get() + 1);
        Ok(())
    })
    .unwrap();
    assert_eq!(calls.get(), 4);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn discovery_uses_the_sender_address_and_limits_repeated_events() {
    let packet = |fingerprint: &str, host: &str| DiscoveryPacket {
        mesa_discovery: true,
        version: "2.0".into(),
        name: "Laptop".into(),
        host: host.into(),
        port: 47888,
        protocol: "https".into(),
        listening: true,
        fingerprint: fingerprint.into(),
    };
    let own = "a".repeat(64);
    let peer = "b".repeat(64);
    let sender: IpAddr = "192.0.2.7".parse().unwrap();
    let mut filter = DiscoveryFilter::new(own.clone());
    let start = Instant::now();
    assert!(filter.admit(packet(&own, "x"), sender, start).is_none());
    assert!(filter
        .admit(packet("not-a-fingerprint", "x"), sender, start)
        .is_none());
    let first = filter
        .admit(packet(&peer, "198.51.100.9"), sender, start)
        .unwrap();
    assert_eq!(first.host, "192.0.2.7");
    // Repeated announcements inside the refresh interval are dropped.
    for step in 1..10 {
        let at = start + Duration::from_millis(step * 200);
        assert!(filter.admit(packet(&peer, "x"), sender, at).is_none());
    }
    // A changed source address is reported at once.
    let moved: IpAddr = "192.0.2.8".parse().unwrap();
    assert!(filter
        .admit(packet(&peer, "x"), moved, start + Duration::from_secs(2))
        .is_some());
    assert!(filter
        .admit(packet(&peer, "x"), moved, start + Duration::from_secs(8))
        .is_some());
    // Many distinct identities in one second are capped.
    let later = start + Duration::from_secs(30);
    let admitted = (0..100)
        .filter(|n| {
            filter
                .admit(packet(&format!("{n:064x}"), "x"), sender, later)
                .is_some()
        })
        .count();
    assert_eq!(admitted, DISCOVERY_MAX_EMITS_PER_SECOND);
}

/// Replays receive results; stops the loop once the script is exhausted.
struct ScriptedDiscoverySocket<'a> {
    script: std::cell::RefCell<std::collections::VecDeque<std::io::Result<Vec<u8>>>>,
    running: &'a AtomicBool,
    announcements: std::cell::Cell<usize>,
}

impl DiscoverySocket for ScriptedDiscoverySocket<'_> {
    fn announce(&self, _payload: &[u8]) {
        self.announcements.set(self.announcements.get() + 1);
    }
    fn receive(&self, buf: &mut [u8]) -> std::io::Result<(usize, std::net::SocketAddr)> {
        let from: std::net::SocketAddr = "192.0.2.7:47887".parse().unwrap();
        match self.script.borrow_mut().pop_front() {
            Some(Ok(bytes)) => {
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok((bytes.len(), from))
            }
            Some(Err(e)) => Err(e),
            None => {
                self.running.store(false, Ordering::Relaxed);
                Err(std::io::ErrorKind::WouldBlock.into())
            }
        }
    }
}

#[test]
fn discovery_survives_windows_receive_errors_without_spinning() {
    let announcement = |fingerprint: String| {
        serde_json::to_vec(&DiscoveryPacket {
            mesa_discovery: true,
            version: "2.0".into(),
            name: "Laptop".into(),
            host: "x".into(),
            port: 47888,
            protocol: "https".into(),
            listening: true,
            fingerprint,
        })
        .unwrap()
    };
    let os_error = |code| Err(std::io::Error::from_raw_os_error(code));
    let mut script: std::collections::VecDeque<std::io::Result<Vec<u8>>> = [
        os_error(10040), // WSAEMSGSIZE: an oversized datagram
        os_error(10054), // WSAECONNRESET: ICMP unreachable after a broadcast
        Err(std::io::ErrorKind::ConnectionReset.into()),
        Ok(announcement("b".repeat(64))),
        Err(std::io::ErrorKind::TimedOut.into()),
    ]
    .into_iter()
    .collect();
    // A persistent error backs off instead of ending discovery.
    script.extend((0..40).map(|_| Err(std::io::Error::other("persistent"))));
    script.push_back(Ok(announcement("c".repeat(64))));
    let running = AtomicBool::new(true);
    let socket = ScriptedDiscoverySocket {
        script: std::cell::RefCell::new(script),
        running: &running,
        announcements: std::cell::Cell::new(0),
    };
    let mut emitted = Vec::new();
    let mut pauses = Vec::new();
    run_discovery_loop(
        &socket,
        &running,
        b"own",
        DiscoveryFilter::new("a".repeat(64)),
        |packet| emitted.push(packet.fingerprint),
        |pause| pauses.push(pause),
    );
    assert_eq!(emitted, vec!["b".repeat(64), "c".repeat(64)]);
    assert_eq!(socket.announcements.get(), 1);
    assert_eq!(pauses.len(), 43);
    assert_eq!(
        pauses[..3],
        [10, 20, 40].map(Duration::from_millis),
        "transient errors pause briefly"
    );
    // Success resets the backoff; a persistent error never pauses for zero
    // time and settles at the one-second ceiling.
    assert_eq!(pauses[3], Duration::from_millis(10));
    assert!(pauses
        .iter()
        .all(|p| !p.is_zero() && *p <= DISCOVERY_ERROR_PAUSE_MAX));
    assert!(pauses[10..].iter().all(|p| *p == DISCOVERY_ERROR_PAUSE_MAX));
}

/// Fails every receive at once, as a socket in a persistent error state does.
struct FailingDiscoverySocket;

impl DiscoverySocket for FailingDiscoverySocket {
    fn announce(&self, _payload: &[u8]) {}
    fn receive(&self, _buf: &mut [u8]) -> std::io::Result<(usize, std::net::SocketAddr)> {
        Err(std::io::Error::other("persistent"))
    }
}

#[test]
fn discovery_stop_does_not_wait_out_a_back_off_pause() {
    let running = Arc::new(AtomicBool::new(true));
    let loop_running = running.clone();
    let handle = std::thread::spawn(move || {
        run_discovery_loop(
            &FailingDiscoverySocket,
            &loop_running,
            b"own",
            DiscoveryFilter::new("a".repeat(64)),
            |_| {},
            |pause| pause_while_running(&loop_running, pause),
        );
    });
    // The pauses reach the one-second ceiling after about 1.3 s.
    std::thread::sleep(Duration::from_millis(1_400));
    let stopped = Instant::now();
    running.store(false, Ordering::Relaxed);
    handle.join().unwrap();
    assert!(
        stopped.elapsed() < Duration::from_millis(300),
        "stop took {:?}",
        stopped.elapsed()
    );
}

#[test]
fn server_runtime_shutdown_does_not_wait_for_long_blocking_work() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let release = Arc::new(AtomicBool::new(false));
    let worker_release = release.clone();
    runtime.spawn_blocking(move || {
        while !worker_release.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let started = Instant::now();
    finish_server_runtime(runtime);
    assert!(started.elapsed() < SERVER_SHUTDOWN_TIMEOUT + Duration::from_secs(1));
    release.store(true, Ordering::Relaxed);
}

/// Child half of `pinned_client_ignores_system_proxy`: the proxy variables are
/// set on this process at spawn, so no running test thread sees them change.
#[test]
#[ignore]
fn pinned_client_proxy_probe() {
    let Ok(target) = std::env::var("MESA_PROXY_PROBE_TARGET") else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let client = build_pinned_client(None, Arc::new(Mutex::new(None))).unwrap();
        let _ = client
            .get(format!("https://{target}/sync/identity"))
            .timeout(Duration::from_secs(1))
            .send()
            .await;
    });
}

#[test]
fn pinned_client_ignores_system_proxy() {
    use std::net::TcpListener;
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    target.set_nonblocking(true).unwrap();
    proxy.set_nonblocking(true).unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sync::tests::pinned_client_proxy_probe",
            "--ignored",
            "--quiet",
        ])
        .env(
            "MESA_PROXY_PROBE_TARGET",
            target.local_addr().unwrap().to_string(),
        )
        .env("HTTPS_PROXY", &proxy_url)
        .env("https_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        proxy.accept().is_err(),
        "sync traffic reached the system proxy"
    );
    assert!(
        target.accept().is_ok(),
        "sync client did not connect directly"
    );
}

#[test]
fn sync_status_answers_while_start_or_stop_holds_the_state_lock() {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (locked, wait_locked) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = state().lock().unwrap();
        locked.send(()).unwrap();
        let _ = held.recv_timeout(Duration::from_secs(10));
    });
    wait_locked.recv().unwrap();
    let (answered, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || answered.send(server_running()).unwrap());
    let status = answer.recv_timeout(Duration::from_secs(1));
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(status.is_ok(), "sync_status waited for the state lock");
}

#[test]
fn unauthenticated_connections_hold_a_slot_briefly() {
    assert_eq!(TLS_HANDSHAKE_TIMEOUT, Duration::from_secs(5));
    assert_eq!(CONNECTION_HEADER_TIMEOUT, Duration::from_secs(5));
    // A Windows checkout may convert the doc to CRLF.
    let doc = include_str!("../../docs/sync.md").replace("\r\n", "\n");
    assert!(doc.contains("TLS handshake within 5 seconds or its\nrequest headers within 5 seconds"));
}

#[test]
fn rejected_request_log_shows_a_bounded_path_without_query() {
    let uri: hyper::Uri = "/sync/file?rel=secret.md&hash=abc".parse().unwrap();
    assert_eq!(rejected_path_for_log(uri.path()), "/sync/file");
    let long = format!("/{}", "a".repeat(500));
    let shown = rejected_path_for_log(&long);
    assert_eq!(shown.chars().count(), 65);
    assert!(shown.ends_with('…'));
}

#[test]
fn every_sync_exit_finishes_progress_and_cancellation_is_a_report() {
    let started = Instant::now();
    let mut ended = Vec::new();
    let report = settle_sync_run(Err("cancelled".into()), started, true, |level, _| {
        ended.push(level.to_string())
    })
    .unwrap();
    assert!(report.cancelled);
    let error = settle_sync_run(
        Err("protocol mismatch".into()),
        started,
        false,
        |level, _| ended.push(level.to_string()),
    );
    assert_eq!(error.err().as_deref(), Some("protocol mismatch"));
    assert_eq!(ended, ["info", "error"]);
    let ok = settle_sync_run(Ok(cancelled_report(started)), started, false, |_, _| {
        panic!("a completed run already emitted its final frame")
    });
    assert!(ok.is_ok());
}

#[test]
fn transfer_limit_errors_name_the_configured_limit_and_pins_must_be_complete() {
    let error = transfer_limit_error(64 * 1024 * 1024).to_string();
    assert!(error.contains("64 MiB"), "{error}");
    assert!(!error.contains("GiB"));
    let full = "AB".repeat(32);
    assert_eq!(normalize_pin(None).unwrap(), None);
    assert_eq!(normalize_pin(Some("  ".into())).unwrap(), None);
    assert_eq!(
        normalize_pin(Some(full.clone())).unwrap(),
        Some(full.to_lowercase())
    );
    let colons = full
        .as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join(":");
    assert_eq!(
        normalize_pin(Some(colons)).unwrap(),
        Some(full.to_lowercase())
    );
    for bad in [
        "zz",
        "abc",
        &"a".repeat(63),
        &format!("{full}00"),
        &format!("{}g", &full[..63]),
    ] {
        assert!(normalize_pin(Some(bad.to_string())).is_err(), "{bad}");
    }
}

/// One slow transfer must not hold back the jobs queued behind its batch: the
/// slow job here ends only after every other job ran.
#[tokio::test]
async fn bounded_runner_refills_slots_while_one_job_is_slow() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let finished = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let mut order = Vec::new();
    let run = run_bounded(
        (0..40usize).collect::<std::collections::VecDeque<_>>(),
        4,
        |job| {
            let finished = finished.clone();
            let peak = peak.clone();
            let active = active.clone();
            async move {
                peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                while job == 0 && finished.load(Ordering::SeqCst) < 39 {
                    tokio::task::yield_now().await;
                }
                active.fetch_sub(1, Ordering::SeqCst);
                finished.fetch_add(1, Ordering::SeqCst);
                job
            }
        },
        |joined| order.push(joined.unwrap()),
    );
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("a slow job blocked the queue");
    assert_eq!(order.len(), 40);
    assert_eq!(order.last(), Some(&0));
    assert!(peak.load(Ordering::SeqCst) <= 4);
}

#[test]
fn manifest_probe_reports_count_and_total_size_only() {
    let entry = |rel: &str, size: u64| ManifestEntry {
        rel: rel.to_string(),
        size,
        hash: "0".repeat(64),
    };
    let files = [
        entry("a.md", 10),
        entry("b.png", 2048),
        entry("c.bin", u64::MAX),
    ];
    let probe = ManifestResult::summarize("f".repeat(64), &files[..2]);
    assert_eq!(
        serde_json::to_value(&probe).unwrap(),
        serde_json::json!({ "fingerprint": "f".repeat(64), "files": 2, "bytes": 2058 })
    );
    assert_eq!(
        ManifestResult::summarize(String::new(), &files).bytes,
        u64::MAX
    );
}

/// The second full scan of a sync run is needed only when the peer's journal
/// ran an operation here; an empty result means no file was touched.
#[test]
fn second_scan_follows_only_a_peer_operation() {
    assert!(!peer_operations_ran(&[]));
    let operation = sync_core::JournalOperation {
        id: "peer:1".into(),
        device: "peer".into(),
        sequence: 1,
        at_ms: 0,
        kind: sync_core::JournalOperationKind::Delete,
        from: "note.md".into(),
        to: None,
        size: 1,
        hash: "00".repeat(32),
    };
    for result in [
        Ok(sync_core::JournalApply::Applied),
        Ok(sync_core::JournalApply::AlreadyApplied),
        Ok(sync_core::JournalApply::Conflict),
        Err("could not move".to_string()),
    ] {
        assert!(peer_operations_ran(&[sync_core::JournalOperationOutcome {
            operation: operation.clone(),
            result,
        }]));
    }
}

/// A research publication waits for sync work that is still writing, even
/// after the request that started it has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exclusive_access_waits_for_blocking_work_after_its_request_ends() {
    let root = std::env::temp_dir().join(format!("mesa-lease-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let lease = RequestLease::new(crate::vaulttransaction::access(&root).await.unwrap());
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let work = lease.spawn_blocking(move || {
        let _ = wait.recv();
    });
    // The request ends and drops its future; the blocking work keeps running.
    drop(lease);
    drop(work);
    let exclusive = tokio::spawn(crate::vaulttransaction::exclusive_access());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!exclusive.is_finished());
    release.send(()).unwrap();
    let granted = tokio::time::timeout(Duration::from_secs(10), exclusive).await;
    drop(granted.unwrap().unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

/// Journal delivery waits for the upload and the peer's apply: longer for a
/// larger body and more operations, never without bound.
#[test]
fn journal_delivery_timeout_grows_with_body_and_operations_and_is_capped() {
    let empty = journal_delivery_timeout(0, 0);
    assert!(empty >= Duration::from_secs(30));
    assert!(journal_delivery_timeout(32 * 1024 * 1024, 0) > empty);
    assert!(journal_delivery_timeout(0, 10_000) > journal_delivery_timeout(0, 10));
    assert!(journal_delivery_timeout(0, 10_000) > Duration::from_secs(60));
    assert_eq!(
        journal_delivery_timeout(usize::MAX, usize::MAX),
        JOURNAL_DELIVERY_MAX
    );
    assert!(JOURNAL_DELIVERY_MAX <= Duration::from_secs(60 * 60));
}

/// A rescan follows when this device's own server changed the vault between
/// the first scan and the end of the journal exchange.
#[test]
fn a_served_vault_change_after_the_scan_forces_a_rescan() {
    assert!(!rescan_needed(&[], 7, 7));
    assert!(rescan_needed(&[], 7, 8));
    let mark = served_vault_changes();
    let dir = std::env::temp_dir().join(format!("mesa-served-change-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("gone.md"), b"gone").unwrap();
    let mut incoming: sync_core::SyncJournal = serde_json::from_str(
        r#"{"version":2,"device":"peer","next_sequence":2,"operations":[],"known":[]}"#,
    )
    .unwrap();
    incoming.operations.push(sync_core::JournalOperation {
        id: "peer:1".into(),
        device: "peer".into(),
        sequence: 1,
        at_ms: 0,
        kind: sync_core::JournalOperationKind::Delete,
        from: "gone.md".into(),
        to: None,
        size: 4,
        hash: crate::hex::sha256_hex(b"gone"),
    });
    let (_, outcomes) = apply_served_journal(&dir, None, &mut incoming).unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(!dir.join("gone.md").exists());
    assert!(rescan_needed(&[], mark, served_vault_changes()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A request may wait for its reply longer than the transfer stall limit:
/// the peer builds a manifest or applies a journal before it answers, and
/// only the request's own total timeout bounds that wait.
#[tokio::test]
async fn a_reply_may_take_longer_than_any_stall_limit() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let handle = std::thread::spawn(move || {
        let request = server.recv().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        request
            .respond(tiny_http::Response::from_string("late"))
            .unwrap();
    });
    let client = build_pinned_client(None, Arc::new(Mutex::new(None))).unwrap();
    // reqwest's client-wide read timeout starts at send and is not reset
    // before the reply, so it must stay unset (its Debug form lists it).
    assert!(!format!("{client:?}").contains("read_timeout"));
    let reply = client
        .get(format!("http://{address}/sync/manifest"))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.text().await.unwrap(), "late");
    handle.join().unwrap();
}

/// The upload watchdog reports a stall only while the body is still being
/// sent and nothing moved for the whole limit.
#[test]
fn an_upload_stalls_only_without_progress_while_its_body_is_being_sent() {
    let limit = Duration::from_secs(60);
    let ms = Duration::from_millis;
    assert_eq!(stall_check(ms(0), 0, 100, limit), StallCheck::Wait(limit));
    assert_eq!(
        stall_check(ms(59_000), 50, 100, limit),
        StallCheck::Wait(ms(1_000))
    );
    assert_eq!(stall_check(limit, 50, 100, limit), StallCheck::Stalled);
    assert_eq!(stall_check(ms(90_000), 99, 100, limit), StallCheck::Stalled);
    // The peer verifies and commits a finished body before it replies.
    assert_eq!(
        stall_check(ms(90_000), 100, 100, limit),
        StallCheck::BodySent
    );
    assert_eq!(stall_check(ms(0), 0, 0, limit), StallCheck::BodySent);

    let progress = UploadProgress::start();
    progress.mark(40);
    progress.mark(60);
    assert_eq!(progress.state().1, 100);
}

/// The upload path end to end. A peer that accepts the connection and stops
/// reading mid-body is reported as stalled; a peer that took the whole body
/// and is slow to reply is left to the request's total timeout; a peer that
/// reads steadily gets the file.
#[tokio::test]
async fn an_upload_to_a_peer_that_stops_reading_is_reported_as_stalled() {
    let dir = std::env::temp_dir().join(format!("mesa-upload-stall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Larger than the loopback socket buffers, so the peer must read it.
    const LARGE: u64 = 32 * 1024 * 1024;
    const SMALL: u64 = 64 * 1024;
    let large = dir.join("large.bin");
    std::fs::write(&large, vec![7u8; LARGE as usize]).unwrap();
    let small = dir.join("small.bin");
    std::fs::write(&small, vec![7u8; SMALL as usize]).unwrap();
    let client = build_pinned_client(None, Arc::new(Mutex::new(None))).unwrap();
    // Accepts connections and holds them open without reading or replying.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent_address = listener.local_addr().unwrap();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let silent = std::thread::spawn(move || {
        let first = listener.accept().unwrap();
        let second = listener.accept().unwrap();
        let _ = held.recv();
        drop((first, second));
    });
    let upload = |path: &Path, address: std::net::SocketAddr, size: u64, total: Duration| {
        let progress = UploadProgress::start();
        let request = client
            .put(format!("http://{address}/sync/file"))
            .timeout(total)
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(upload_body(std::fs::File::open(path).unwrap(), &progress));
        (request, progress)
    };

    // Mid-body: the watchdog fires long before the 60 s total timeout.
    let (request, progress) = upload(&large, silent_address, LARGE, Duration::from_secs(60));
    let started = Instant::now();
    let result = send_upload(request, &progress, LARGE, Duration::from_millis(500)).await;
    assert_eq!(result.err().as_deref(), Some(TRANSFER_STALLED));
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(progress.state().1 < LARGE);

    // Whole body handed over: the short stall limit no longer applies, and
    // the total timeout ends the wait.
    let (request, progress) = upload(&small, silent_address, SMALL, Duration::from_millis(1500));
    let started = Instant::now();
    let result = send_upload(request, &progress, SMALL, Duration::from_millis(100)).await;
    assert!(result.is_err());
    assert!(started.elapsed() >= Duration::from_millis(1400));
    release.send(()).unwrap();
    silent.join().unwrap();

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let reader = std::thread::spawn(move || {
        let mut request = server.recv().unwrap();
        let mut body = Vec::new();
        std::io::Read::read_to_end(request.as_reader(), &mut body).unwrap();
        request.respond(tiny_http::Response::empty(200)).unwrap();
        body.len() as u64
    });
    let (request, progress) = upload(&large, address, LARGE, Duration::from_secs(120));
    let reply = send_upload(request, &progress, LARGE, Duration::from_secs(60))
        .await
        .unwrap();
    assert!(reply.status().is_success());
    assert_eq!(reader.join().unwrap(), LARGE);
    assert_eq!(progress.state().1, LARGE);
    std::fs::remove_dir_all(&dir).unwrap();
}
