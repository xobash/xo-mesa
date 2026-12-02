use super::*;

async fn accepted_connection<T>(
    accepted: std::io::Result<T>,
    warned: &mut bool,
    warn: impl FnOnce(&std::io::Error),
) -> Option<T> {
    match accepted {
        Err(error) => {
            if !*warned {
                warn(&error);
                *warned = true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            None
        }
        Ok(connection) => Some(connection),
    }
}

/// Wait for the next peer without a poll timer. `None` means a stop request
/// woke the listener; the caller rechecks its running flag.
async fn next_connection(
    listener: &TcpListener,
    stop: &tokio::sync::Notify,
) -> Option<std::io::Result<(tokio::net::TcpStream, SocketAddr)>> {
    tokio::select! {
        _ = stop.notified() => None,
        accepted = listener.accept() => Some(accepted),
    }
}

#[cfg(test)]
mod accept_tests {
    use super::*;

    #[test]
    fn a_failed_server_setup_is_reported_and_never_serves() {
        let served = Arc::new(AtomicBool::new(false));
        let flag = served.clone();
        let failed = spawn_when_ready(
            || Err::<(), String>("sync runtime failed: no threads".into()),
            move |()| flag.store(true, Ordering::SeqCst),
            Duration::from_secs(5),
        );
        assert!(failed.is_err_and(|error| error.contains("no threads")));
        assert!(!served.load(Ordering::SeqCst));

        let flag = served.clone();
        let started = spawn_when_ready(
            || Ok(7u8),
            move |value| flag.store(value == 7, Ordering::SeqCst),
            Duration::from_secs(5),
        )
        .expect("setup succeeded");
        started.join().expect("server thread");
        assert!(served.load(Ordering::SeqCst));

        let slow = spawn_when_ready(
            || {
                std::thread::sleep(Duration::from_millis(300));
                Ok(())
            },
            |()| {},
            Duration::from_millis(20),
        );
        assert!(
            slow.is_err(),
            "a setup that never reports is a failed start"
        );
    }

    #[test]
    fn the_server_runtime_takes_a_bound_listener() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let (runtime, listener) = server_runtime(listener).expect("runtime and listener");
        assert!(listener.local_addr().is_ok());
        drop(listener);
        finish_server_runtime(runtime);
    }

    #[tokio::test]
    async fn repeated_accept_errors_back_off_and_warn_once() {
        let mut warned = false;
        let mut warnings = 0;
        let start = tokio::time::Instant::now();
        for _ in 0..3 {
            let result = accepted_connection::<()>(
                Err(std::io::Error::other("forced accept failure")),
                &mut warned,
                |_| warnings += 1,
            )
            .await;
            assert!(result.is_none());
        }
        assert!(start.elapsed() >= Duration::from_millis(150));
        assert_eq!(warnings, 1);
        assert_eq!(
            accepted_connection(Ok(7), &mut warned, |_| panic!("success warned")).await,
            Some(7)
        );
    }

    /// The idle listener has no poll timer, so a stop request must wake it,
    /// including one sent before the listener started to wait.
    #[tokio::test]
    async fn stop_wakes_an_idle_listener_and_a_peer_still_connects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = tokio::sync::Notify::new();

        let client = tokio::net::TcpStream::connect(addr);
        let (accepted, client) = tokio::join!(next_connection(&listener, &stop), client);
        assert!(accepted.is_some_and(|connection| connection.is_ok()));
        drop(client);

        stop.notify_one();
        let woke = tokio::time::timeout(Duration::from_secs(5), next_connection(&listener, &stop))
            .await
            .expect("a stop request did not wake the listener");
        assert!(woke.is_none());
    }
}

pub(super) type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub(super) type HyperBody = http_body_util::combinators::BoxBody<Bytes, BoxError>;

pub(super) fn hyper_response(code: StatusCode, body: impl Into<Bytes>) -> HyperResponse<HyperBody> {
    let body = Full::new(body.into())
        .map_err(|never| match never {})
        .boxed();
    let mut resp = HyperResponse::new(body);
    *resp.status_mut() = code;
    resp
}

pub(super) fn hyper_json(body: String) -> HyperResponse<HyperBody> {
    let mut resp = hyper_response(StatusCode::OK, body);
    resp.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    resp
}

pub(super) fn hyper_auth_ok(req: &HyperRequest<Incoming>, token: &str) -> bool {
    req.headers()
        .get(hyper::header::AUTHORIZATION)
        .is_some_and(|value| {
            value
                .to_str()
                .map(|value| crate::bearer::matches(value, token))
                .unwrap_or(false)
        })
}

/// Ends the connection after this response. Every response to a request
/// without a valid credential carries it, so an unauthenticated client cannot
/// keep a pooled connection slot alive with a trickle of rejected requests.
pub(super) fn closing(mut response: HyperResponse<HyperBody>) -> HyperResponse<HyperBody> {
    response.headers_mut().insert(
        hyper::header::CONNECTION,
        hyper::header::HeaderValue::from_static("close"),
    );
    response
}

/// Admits a protected request or returns the rejection status to send.
pub(super) fn authenticate_request(
    req: &HyperRequest<Incoming>,
    peer: IpAddr,
    auth_limiter: &AuthLimiter,
    credential: &str,
) -> Result<(), StatusCode> {
    if auth_limiter.blocked(peer) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let authorized = hyper_auth_ok(req, credential);
    auth_limiter.record(peer, authorized);
    if authorized {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

/// The closing response for a status from `authenticate_request`.
pub(super) fn rejection(status: StatusCode) -> HyperResponse<HyperBody> {
    let message = if status == StatusCode::TOO_MANY_REQUESTS {
        "too many attempts"
    } else {
        "unauthorized"
    };
    closing(hyper_response(status, message))
}

// A credential is scoped to the server certificate. First contact may trust
// the wrong certificate, but it must never reveal the reusable shared key.
pub(super) fn scoped_sync_credential(key: &str, fingerprint: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    hex_bytes(hmac::sign(&key, format!("mesa-sync-cert-v1:{fingerprint}").as_bytes()).as_ref())
}

pub(super) use crate::hex::encode as hex_bytes;

pub(super) fn nonce() -> Result<[u8; 32], String> {
    crate::hex::random_bytes::<32>().ok_or_else(|| "Could not create sync challenge.".to_string())
}

pub(super) fn server_proof(key: &str, challenge: &[u8; 32], fingerprint: &str) -> hmac::Tag {
    let secret = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    let mut message = b"mesa-sync-server-v1:".to_vec();
    message.extend_from_slice(challenge);
    message.extend_from_slice(fingerprint.as_bytes());
    hmac::sign(&secret, &message)
}

pub(super) fn verify_server_proof(
    key: &str,
    challenge: &[u8; 32],
    fingerprint: &str,
    proof: &[u8],
) -> bool {
    let secret = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    let mut message = b"mesa-sync-server-v1:".to_vec();
    message.extend_from_slice(challenge);
    message.extend_from_slice(fingerprint.as_bytes());
    hmac::verify(&secret, &message, proof).is_ok()
}

pub(super) fn parse_identity_request(query: &str) -> Option<([u8; 33], [u8; 32])> {
    let (message, nonce) = query.strip_prefix("pake=")?.split_once("&nonce=")?;
    Some((
        crate::hex::decode_exact::<33>(message)?,
        crate::hex::decode_exact::<32>(nonce)?,
    ))
}
pub(super) fn make_identity_proof(
    key: &str,
    message: &[u8],
    challenge: &[u8; 32],
    fingerprint: &str,
) -> Result<IdentityProof, String> {
    let (state, reply) = Spake2::<Ed25519Group>::start_b(
        &Password::new(key.as_bytes()),
        &PakeIdentity::new(b"mesa-sync-client-v3"),
        &PakeIdentity::new(b"mesa-sync-server-v3"),
    );
    let session = state.finish(message).map_err(|_| "invalid key exchange")?;
    Ok(IdentityProof {
        message: hex_bytes(&reply),
        proof: hex_bytes(server_proof(&hex_bytes(&session), challenge, fingerprint).as_ref()),
    })
}

#[derive(Serialize, Deserialize)]
pub(super) struct IdentityProof {
    pub(super) message: String,
    pub(super) proof: String,
}

/// An unauthenticated request controls its URI: log only a bounded path,
/// never its query, so the console cannot be flooded or carry attacker data.
pub(super) fn rejected_path_for_log(path: &str) -> String {
    const MAX_CHARS: usize = 64;
    let mut shown: String = path
        .chars()
        .take(MAX_CHARS)
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect();
    if path.chars().nth(MAX_CHARS).is_some() {
        shown.push('…');
    }
    shown
}

/// Serves one HTTP/1 connection. Request headers must arrive within
/// `header_timeout`, which also closes idle keep-alive connections, and the
/// whole connection is drained and closed after `CONNECTION_LIFETIME`.
/// Unauthenticated responses close the connection (`closing`), so
/// unauthenticated hosts cannot hold the small connection pool open.
pub(super) async fn serve_bounded<I, S>(io: I, service: S, header_timeout: Duration)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin,
    S: hyper::service::HttpService<Incoming, ResBody = HyperBody>,
    S::Error: Into<BoxError>,
{
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(header_timeout)
        .serve_connection(io, service);
    let mut connection = std::pin::pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => return,
        _ = tokio::time::sleep(CONNECTION_LIFETIME) => {}
    }
    // Finish the request in flight, then close.
    connection.as_mut().graceful_shutdown();
    let _ = tokio::time::timeout(CONNECTION_DRAIN, connection).await;
}

/// Concurrent connections allowed per source address (IPv6 per /64), below the
/// global limit, so one LAN host cannot take every slot.
#[derive(Default)]
pub(super) struct PeerSlots(pub(super) Mutex<HashMap<IpAddr, usize>>);

pub(super) struct PeerSlot {
    slots: Arc<PeerSlots>,
    peer: IpAddr,
}

impl PeerSlots {
    pub(super) fn acquire(slots: &Arc<Self>, peer: IpAddr) -> Option<PeerSlot> {
        let peer = AuthLimiter::bucket(peer);
        let mut counts = slots.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.entry(peer).or_insert(0);
        if *count >= PEER_CONNECTION_LIMIT {
            return None;
        }
        *count += 1;
        Some(PeerSlot {
            slots: slots.clone(),
            peer,
        })
    }
}

impl Drop for PeerSlot {
    fn drop(&mut self) {
        let mut counts = self.slots.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.peer) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.peer);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct AuthLimiter(Mutex<HashMap<IpAddr, (u8, Instant)>>);

impl AuthLimiter {
    pub(super) fn bucket(peer: IpAddr) -> IpAddr {
        match peer {
            IpAddr::V4(_) => peer,
            IpAddr::V6(address) => {
                let mut octets = address.octets();
                octets[8..].fill(0);
                IpAddr::V6(octets.into())
            }
        }
    }

    fn blocked_locked(attempts: &mut HashMap<IpAddr, (u8, Instant)>, peer: IpAddr) -> bool {
        match attempts.get(&peer).copied() {
            Some((count, since)) if count >= 5 && since.elapsed() < Duration::from_secs(60) => true,
            Some((_, since)) if since.elapsed() >= Duration::from_secs(60) => {
                attempts.remove(&peer);
                false
            }
            _ => false,
        }
    }

    fn blocked(&self, peer: IpAddr) -> bool {
        let Ok(mut attempts) = self.0.lock() else {
            return true;
        };
        Self::blocked_locked(&mut attempts, Self::bucket(peer))
    }

    fn record_locked(attempts: &mut HashMap<IpAddr, (u8, Instant)>, peer: IpAddr, valid: bool) {
        if valid {
            attempts.remove(&peer);
            return;
        }
        if attempts.len() >= 4096 && !attempts.contains_key(&peer) {
            attempts.retain(|_, (_, since)| since.elapsed() < Duration::from_secs(60));
            if attempts.len() >= 4096 {
                if let Some(oldest) = attempts
                    .iter()
                    .min_by_key(|(_, (_, since))| since)
                    .map(|(peer, _)| *peer)
                {
                    attempts.remove(&oldest);
                }
            }
        }
        let entry = attempts.entry(peer).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
    }

    fn record(&self, peer: IpAddr, valid: bool) {
        let Ok(mut attempts) = self.0.lock() else {
            return;
        };
        Self::record_locked(&mut attempts, Self::bucket(peer), valid);
    }

    fn admit_identity(&self, peer: IpAddr) -> bool {
        let Ok(mut attempts) = self.0.lock() else {
            return false;
        };
        let peer = Self::bucket(peer);
        if Self::blocked_locked(&mut attempts, peer) {
            return false;
        }
        Self::record_locked(&mut attempts, peer, false);
        true
    }
}

#[cfg(test)]
mod auth_limit_tests {
    use super::{require_sync_key, AuthLimiter};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn file_limit_is_safe_by_default_and_explicitly_bounded() {
        use super::parse_transfer_limit;
        assert_eq!(parse_transfer_limit(None).unwrap(), 64 * 1024 * 1024);
        assert_eq!(
            parse_transfer_limit(Some("256")).unwrap(),
            256 * 1024 * 1024
        );
        for value in ["0", "257", "-1", "", "no", "18446744073709551615"] {
            assert!(parse_transfer_limit(Some(value)).is_err());
        }
    }

    #[test]
    fn upload_bytes_are_bounded_across_concurrency_failure_and_ipv6_rotation() {
        use super::{UploadBudget, MAX_INFLIGHT_PUT_BYTES, PEER_UPLOAD_BYTES_PER_HOUR};
        use std::time::{Duration, Instant};
        let budget = UploadBudget::default();
        let now = Instant::now();
        let peer: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let rotated: IpAddr = "2001:db8:1:2::2".parse().unwrap();
        let reservation = budget.reserve(peer, MAX_INFLIGHT_PUT_BYTES, now).unwrap();
        assert!(budget.reserve(rotated, 1, now).is_err());
        drop(reservation);
        for _ in 1..(PEER_UPLOAD_BYTES_PER_HOUR / MAX_INFLIGHT_PUT_BYTES) {
            drop(
                budget
                    .reserve(rotated, MAX_INFLIGHT_PUT_BYTES, now)
                    .unwrap(),
            );
        }
        assert!(budget.reserve(peer, 1, now).is_err());
        drop(
            budget
                .reserve(peer, 1, now + Duration::from_secs(3600))
                .unwrap(),
        );
        assert_eq!(budget.state.lock().unwrap().inflight, 0);
    }

    #[test]
    fn five_failures_block_one_peer_without_blocking_others() {
        let limiter = AuthLimiter::default();
        let first = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        let second = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));
        for _ in 0..5 {
            assert!(!limiter.blocked(first));
            limiter.record(first, false);
        }
        assert!(limiter.blocked(first));
        assert!(!limiter.blocked(second));
        limiter.record(second, false);
        limiter.record(second, true);
        assert!(!limiter.blocked(second));
    }

    #[test]
    fn identity_probes_are_limited_and_ipv6_uses_a_shared_prefix() {
        let limiter = AuthLimiter::default();
        let first = IpAddr::V6("2001:db8:1:2::1".parse::<Ipv6Addr>().unwrap());
        let same_prefix = IpAddr::V6("2001:db8:1:2::2".parse::<Ipv6Addr>().unwrap());
        let other_prefix = IpAddr::V6("2001:db8:1:3::1".parse::<Ipv6Addr>().unwrap());
        for _ in 0..5 {
            assert!(limiter.admit_identity(first));
        }
        assert!(!limiter.admit_identity(same_prefix));
        assert!(limiter.admit_identity(other_prefix));
    }

    #[test]
    fn a_full_limiter_still_records_new_peers() {
        let limiter = AuthLimiter::default();
        for number in 0..4096u16 {
            limiter.record(
                IpAddr::V4(Ipv4Addr::new(198, 18, (number >> 8) as u8, number as u8)),
                false,
            );
        }
        let newest = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
        for _ in 0..5 {
            limiter.record(newest, false);
        }
        assert!(limiter.blocked(newest));
        assert_eq!(limiter.0.lock().unwrap().len(), 4096);
    }

    #[test]
    fn sync_key_requires_32_bytes_of_lowercase_hex() {
        assert!(require_sync_key(
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
        )
        .is_ok());
        assert!(require_sync_key(&"a".repeat(64)).is_err());
        assert!(require_sync_key(&"01234567".repeat(8)).is_err());
        for key in [
            "A".repeat(64),
            "g".repeat(64),
            "a".repeat(63),
            "a".repeat(65),
        ] {
            assert!(require_sync_key(&key).is_err());
        }
    }
}

pub(super) fn receive_error_status(error: &sync_core::ReceiveError) -> StatusCode {
    match error {
        sync_core::ReceiveError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        sync_core::ReceiveError::HashMismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        sync_core::ReceiveError::Read(_) | sync_core::ReceiveError::SizeMismatch { .. } => {
            StatusCode::BAD_REQUEST
        }
        sync_core::ReceiveError::Write(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[cfg(not(unix))]
pub(super) fn open_sync_file_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    sync_core::open_file_no_follow(path)
}

/// Next body frame. A sender that stays silent past the idle limit yields an
/// error rather than a clean end, so a stalled body is never taken as complete
/// and never holds a connection slot.
async fn next_body_frame(body: &mut Incoming) -> Option<Result<Frame<Bytes>, ()>> {
    match tokio::time::timeout(REQUEST_BODY_IDLE_TIMEOUT, body.frame()).await {
        Ok(frame) => frame.map(|frame| frame.map_err(|_| ())),
        Err(_) => Some(Err(())),
    }
}

pub(super) async fn handle_hyper(
    mut req: HyperRequest<Incoming>,
    root: Arc<PathBuf>,
    token: Arc<String>,
    app: tauri::AppHandle,
    peer: IpAddr,
    auth_limiter: Arc<AuthLimiter>,
) -> HyperResponse<HyperBody> {
    let method = req.method().clone();
    if method == HyperMethod::GET && req.uri().path() == "/sync/identity" {
        return serve_identity(&req, &token, &app, peer, &auth_limiter).await;
    }
    let fingerprint = match get_identity_async(&app).await {
        Ok(identity) => identity.fingerprint.clone(),
        Err(_) => {
            return closing(hyper_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "identity unavailable",
            ))
        }
    };
    if let Err(status) = authenticate_request(
        &req,
        peer,
        &auth_limiter,
        &scoped_sync_credential(&token, &fingerprint),
    ) {
        if status == StatusCode::UNAUTHORIZED {
            emit_log(
                &app,
                "warn",
                format!(
                    "[serve] rejected {} {} — bad or missing sync key",
                    method,
                    rejected_path_for_log(req.uri().path())
                ),
            );
        }
        return rejection(status);
    }
    if method == HyperMethod::OPTIONS {
        return hyper_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let access = match crate::vaulttransaction::access(&root).await {
        Ok(guard) => RequestLease::new(guard),
        Err(error) => return hyper_response(StatusCode::CONFLICT, error),
    };

    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();

    if path == "/activity" && method == HyperMethod::POST {
        return serve_activity(&mut req, &app).await;
    }

    if path == "/sync/manifest" && method == HyperMethod::GET {
        return serve_manifest(&root, &app, &access).await;
    }

    if path == "/sync/journal" && method == HyperMethod::GET {
        return serve_journal_get(&root, &access).await;
    }

    if path == "/sync/journal" && method == HyperMethod::PUT {
        return serve_journal_put(&mut req, &root, &app, &access).await;
    }

    if path == "/sync/base" && method == HyperMethod::PUT {
        return serve_base_put(&mut req, &root, &access).await;
    }

    if path == "/sync/file" {
        return serve_file(&mut req, &root, &app, peer, &method, &query, &access).await;
    }

    hyper_response(StatusCode::NOT_FOUND, "not found")
}

/// One request's vault access lease, shared with its blocking work. A
/// blocking task keeps running after its request future is dropped (client
/// disconnect, server shutdown), so each task holds a clone: the lease ends
/// only when the request and all of its blocking work have ended.
#[derive(Clone)]
pub(super) struct RequestLease {
    _held: Arc<tokio::sync::RwLockReadGuard<'static, ()>>,
}

impl RequestLease {
    pub(super) fn new(guard: tokio::sync::RwLockReadGuard<'static, ()>) -> Self {
        Self {
            _held: Arc::new(guard),
        }
    }

    /// `tokio::task::spawn_blocking` holding this lease until `work` returns.
    pub(super) fn spawn_blocking<F, R>(&self, work: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let lease = self.clone();
        tokio::task::spawn_blocking(move || {
            let _lease = lease;
            work()
        })
    }
}

/// `GET /sync/identity`: unauthenticated first contact (key exchange proof).
async fn serve_identity(
    req: &HyperRequest<Incoming>,
    token: &str,
    app: &tauri::AppHandle,
    peer: IpAddr,
    auth_limiter: &AuthLimiter,
) -> HyperResponse<HyperBody> {
    // First contact is unauthenticated; the client continues on a fresh
    // pinned connection, so this one always closes.
    if !auth_limiter.admit_identity(peer) {
        return closing(hyper_response(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts",
        ));
    }
    let Some((message, challenge)) = parse_identity_request(req.uri().query().unwrap_or("")) else {
        return closing(hyper_response(
            StatusCode::BAD_REQUEST,
            "invalid key exchange",
        ));
    };
    let identity = match get_identity_async(app).await {
        Ok(identity) => identity,
        Err(_) => {
            return closing(hyper_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "identity unavailable",
            ))
        }
    };
    closing(
        match make_identity_proof(token, &message, &challenge, &identity.fingerprint) {
            Ok(proof) => hyper_json(serde_json::to_string(&proof).expect("serializable proof")),
            Err(_) => hyper_response(StatusCode::BAD_REQUEST, "invalid key exchange"),
        },
    )
}

/// `POST /activity`: forward a bounded UTF-8 body as the `activity` event.
async fn serve_activity(
    req: &mut HyperRequest<Incoming>,
    app: &tauri::AppHandle,
) -> HyperResponse<HyperBody> {
    let mut body = Vec::new();
    while let Some(frame) = next_body_frame(req.body_mut()).await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(_) => return hyper_response(StatusCode::BAD_REQUEST, "read error"),
        };
        if let Some(bytes) = frame.data_ref() {
            if body.len().saturating_add(bytes.len()) > MAX_ACTIVITY_BYTES {
                return hyper_response(StatusCode::PAYLOAD_TOO_LARGE, "activity body too large");
            }
            body.extend_from_slice(bytes);
        }
    }
    match String::from_utf8(body) {
        Ok(body) => {
            let _ = app.emit("activity", body);
            hyper_response(StatusCode::OK, "ok")
        }
        Err(_) => hyper_response(StatusCode::BAD_REQUEST, "read error"),
    }
}

/// `GET /sync/manifest`: a complete manifest, or 503 when the scan skipped a path.
async fn serve_manifest(
    root: &Arc<PathBuf>,
    app: &tauri::AppHandle,
    access: &RequestLease,
) -> HyperResponse<HyperBody> {
    let started = Instant::now();
    let manifest_root = root.as_ref().clone();
    // Journal reconciliation takes a std mutex and fsyncs: keep it on the
    // blocking pool with the scan.
    let (entries, skipped, reconciled) = match access
        .spawn_blocking(move || {
            let _scan_guard = manifest_lock()
                .lock()
                .map_err(|_| "manifest lock poisoned".to_string())?;
            let (entries, skipped) = sync_core::build_manifest(&manifest_root);
            let reconciled = if skipped.is_empty() {
                sync_core::reconcile_complete_journal(&manifest_root, &entries, &skipped)
                    .map(|reconciled| reconciled.warning)
                    .map_err(|error| error.to_string())
            } else {
                Ok(None)
            };
            Ok::<_, String>((entries, skipped, reconciled))
        })
        .await
    {
        Ok(Ok(manifest)) => manifest,
        Ok(Err(error)) => return hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error),
        Err(error) => return hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    if !skipped.is_empty() {
        for (rel, err) in &skipped {
            emit_log(
                app,
                "warn",
                format!("[serve] manifest incomplete at {rel}: {err}"),
            );
        }
        // A partial manifest is not a safe sync baseline.  Returning an
        // explicit failure prevents both current and older peers from
        // interpreting omitted paths as deletion or rename intent.
        return hyper_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "vault scan incomplete; fix the listed path and retry",
        );
    }
    match reconciled {
        Ok(Some(warning)) => emit_log(app, "warn", format!("[serve] {warning}")),
        Ok(None) => {}
        Err(error) => emit_log(
            app,
            "warn",
            format!("[serve] journal reconciliation failed: {error}"),
        ),
    }
    emit_log(
        app,
        "info",
        format!(
            "[serve] manifest served — {} files in {}ms",
            entries.len(),
            started.elapsed().as_millis()
        ),
    );
    hyper_json(sync_core::manifest_to_json(&entries))
}

/// `GET /sync/journal`: this vault's journal in wire form.
async fn serve_journal_get(root: &Arc<PathBuf>, access: &RequestLease) -> HyperResponse<HyperBody> {
    let journal_root = root.as_ref().clone();
    let loaded = access
        .spawn_blocking(move || {
            let journal = sync_core::load_journal_for_wire(&journal_root)
                .map_err(|error| format!("journal unavailable: {error}"))?;
            sync_core::journal_wire_bytes(&journal)
                .map(|bytes| String::from_utf8(bytes).expect("JSON is UTF-8"))
                .map_err(|error| format!("journal encode failed: {error}"))
        })
        .await;
    match loaded {
        Ok(Ok(body)) => hyper_json(body),
        Ok(Err(error)) => hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error),
        Err(error) => hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// The blocking step of `PUT /sync/journal`. Notes a possible vault change
/// when an operation ran or the apply failed part way.
pub(super) fn apply_served_journal(
    root: &Path,
    sender: Option<&str>,
    incoming: &mut sync_core::SyncJournal,
) -> Result<
    (
        sync_core::SyncJournal,
        Vec<sync_core::JournalOperationOutcome>,
    ),
    String,
> {
    sync_core::accept_peer_journal(incoming, "peer journal").map_err(|error| error.to_string())?;
    let applied = sync_core::apply_bound_incoming_journal(root, sender, incoming);
    if applied
        .as_ref()
        .map_or(true, |(_, outcomes)| !outcomes.is_empty())
    {
        note_served_vault_change();
    }
    applied.map_err(|error| error.to_string())
}

/// `PUT /sync/journal`: apply the peer's journal operations, reply with ours.
async fn serve_journal_put(
    req: &mut HyperRequest<Incoming>,
    root: &Arc<PathBuf>,
    app: &tauri::AppHandle,
    access: &RequestLease,
) -> HyperResponse<HyperBody> {
    // The shared sync key authenticates incoming requests. This identity
    // associates their journal participant with the saved peer for retirement;
    // it is not a substitute for the client's TLS server pin.
    let sender_fingerprint = req
        .headers()
        .get("x-mesa-fingerprint")
        .and_then(|value| value.to_str().ok())
        .and_then(crate::hex::normalize_hex64);
    // Journal operations are control-plane data, not ordinary vault files.
    // Apply them while the receiver owns the request so an initiator's
    // delete cannot be immediately reintroduced by the receiver's stale
    // manifest during that same sync.
    let mut body = Vec::new();
    while let Some(frame) = next_body_frame(req.body_mut()).await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(_) => return hyper_response(StatusCode::BAD_REQUEST, "could not read journal"),
        };
        if let Some(bytes) = frame.data_ref() {
            if body.len().saturating_add(bytes.len()) > sync_core::MAX_JOURNAL_WIRE_BYTES {
                return hyper_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "journal exceeds the 32 MiB exchange limit",
                );
            }
            body.extend_from_slice(bytes);
        }
    }
    let mut incoming: sync_core::SyncJournal = match serde_json::from_slice(&body) {
        Ok(journal) => journal,
        Err(_) => return hyper_response(StatusCode::BAD_REQUEST, "invalid sync journal"),
    };
    let root_for_apply = root.as_ref().clone();
    let result = access
        .spawn_blocking(move || {
            apply_served_journal(
                &root_for_apply,
                sender_fingerprint.as_deref(),
                &mut incoming,
            )
        })
        .await;
    match result {
        Ok(Ok((journal, outcomes))) => {
            for outcome in outcomes {
                match outcome.result {
                    Ok(sync_core::JournalApply::Applied | sync_core::JournalApply::AlreadyApplied) => emit_log(app, "info", format!("[serve] applied peer journal operation {}", outcome.operation.id)),
                    Ok(sync_core::JournalApply::Conflict) => emit_log(app, "warn", format!("[serve] preserved local bytes for conflicting peer journal operation {}", outcome.operation.id)),
                    Err(error) => emit_log(app, "warn", format!("[serve] peer journal operation {} failed: {error}", outcome.operation.id)),
                }
            }
            sync_core::journal_wire_bytes(&journal)
                .map(|bytes| String::from_utf8(bytes).expect("JSON is UTF-8"))
                .map(hyper_json)
                .unwrap_or_else(|error| {
                    hyper_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("journal encode failed: {error}"),
                    )
                })
        }
        Ok(Err(error)) => hyper_response(StatusCode::CONFLICT, error),
        Err(error) => hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// `PUT /sync/base`: store the common baseline with the sending peer.
async fn serve_base_put(
    req: &mut HyperRequest<Incoming>,
    root: &Arc<PathBuf>,
    access: &RequestLease,
) -> HyperResponse<HyperBody> {
    // The fingerprint is self-reported by a shared-key holder, who is fully
    // trusted; it selects a bound record and is not client authentication.
    let Some(sender) = req
        .headers()
        .get("x-mesa-fingerprint")
        .and_then(|value| value.to_str().ok())
        .and_then(crate::hex::normalize_hex64)
    else {
        return hyper_response(StatusCode::BAD_REQUEST, "missing peer identity");
    };
    let mut body = Vec::new();
    while let Some(frame) = next_body_frame(req.body_mut()).await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(_) => return hyper_response(StatusCode::BAD_REQUEST, "could not read sync base"),
        };
        if let Some(bytes) = frame.data_ref() {
            if body.len().saturating_add(bytes.len()) > sync_core::MAX_JOURNAL_WIRE_BYTES {
                return hyper_response(StatusCode::PAYLOAD_TOO_LARGE, "sync base exceeds 32 MiB");
            }
            body.extend_from_slice(bytes);
        }
    }
    let offered: Vec<sync_core::JournalEntry> = match serde_json::from_slice(&body) {
        Ok(entries) => entries,
        Err(_) => return hyper_response(StatusCode::BAD_REQUEST, "invalid sync base"),
    };
    let base_root = root.as_ref().clone();
    let result = access
        .spawn_blocking(move || -> Result<(), String> {
            let _scan_guard = manifest_lock().lock().map_err(|error| error.to_string())?;
            let (current, skipped) = sync_core::build_manifest(&base_root);
            drop(_scan_guard);
            if !skipped.is_empty() {
                return Err("receiver scan is incomplete".into());
            }
            let offered: Vec<ManifestEntry> = offered
                .into_iter()
                .filter_map(|entry| {
                    sync_core::is_peer_rel(&entry.rel).then_some(ManifestEntry {
                        rel: entry.rel,
                        size: entry.size,
                        hash: entry.hash,
                    })
                })
                .collect();
            let common = sync_core::common_baseline(&current, &offered);
            sync_core::save_bound_peer_baseline(&base_root, &sender, common)
                .map_err(|error| error.to_string())
        })
        .await;
    match result {
        Ok(Ok(())) => hyper_response(StatusCode::OK, "ok"),
        Ok(Err(error)) => hyper_response(StatusCode::CONFLICT, error),
        Err(error) => hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// `/sync/file?rel=`: `GET` streams a confined vault file; `PUT` stages,
/// verifies and commits an upload.
async fn serve_file(
    req: &mut HyperRequest<Incoming>,
    root: &Arc<PathBuf>,
    app: &tauri::AppHandle,
    peer: IpAddr,
    method: &HyperMethod,
    query: &str,
    access: &RequestLease,
) -> HyperResponse<HyperBody> {
    let Some(rel) = sync_core::query_param(query, "rel") else {
        return hyper_response(StatusCode::BAD_REQUEST, "missing rel");
    };
    let Some(full) = sync_core::peer_join_confined(root, &rel) else {
        emit_log(app, "warn", format!("[serve] rejected unsafe path {rel:?}"));
        return hyper_response(StatusCode::BAD_REQUEST, "bad path");
    };
    if method == HyperMethod::GET {
        return serve_file_get(root, rel, full, access).await;
    }
    if method == HyperMethod::PUT {
        return serve_file_put(req, root, app, peer, query, (rel, full), access).await;
    }
    hyper_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

/// `GET /sync/file`: stream the confined file without following links. Unix
/// reopens `rel` under the held `root`; other platforms open `full`.
async fn serve_file_get(
    #[cfg_attr(not(unix), allow(unused_variables))] root: &Arc<PathBuf>,
    #[cfg_attr(not(unix), allow(unused_variables))] rel: String,
    #[cfg_attr(unix, allow(unused_variables))] full: PathBuf,
    access: &RequestLease,
) -> HyperResponse<HyperBody> {
    #[cfg(not(unix))]
    let path = full.clone();
    #[cfg(unix)]
    let root_for_read = root.clone();
    #[cfg(unix)]
    let rel_for_read = rel.clone();
    let file = match access
        .spawn_blocking(move || {
            #[cfg(unix)]
            {
                sync_core::RootedTarget::resolve(&root_for_read, &rel_for_read, false)?.open_read()
            }
            #[cfg(not(unix))]
            {
                open_sync_file_no_follow(&path)
            }
        })
        .await
    {
        Ok(Ok(file)) => tokio::fs::File::from_std(file),
        Ok(Err(_)) => return hyper_response(StatusCode::NOT_FOUND, "not found"),
        Err(_) => return hyper_response(StatusCode::INTERNAL_SERVER_ERROR, "file open failed"),
    };
    let stream = ReaderStream::with_capacity(file, TRANSFER_CHUNK_BYTES).map(|chunk| {
        chunk
            .map(Frame::data)
            .map_err(|error| Box::new(error) as BoxError)
    });
    HyperResponse::builder()
        .status(StatusCode::OK)
        .body(BodyExt::boxed(StreamBody::new(stream)))
        .unwrap_or_else(|_| {
            hyper_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "response construction failed",
            )
        })
}

/// `PUT /sync/file`: stage within the admitted byte budget, verify, then
/// commit as a create or as a replace of the `If-Match` base.
async fn serve_file_put(
    req: &mut HyperRequest<Incoming>,
    root: &Arc<PathBuf>,
    app: &tauri::AppHandle,
    peer: IpAddr,
    query: &str,
    (rel, full): (String, PathBuf),
    access: &RequestLease,
) -> HyperResponse<HyperBody> {
    let prior = match req.headers().get(hyper::header::IF_MATCH) {
        None => None,
        Some(value) => {
            let parsed = value
                .to_str()
                .ok()
                .and_then(|text| text.strip_prefix('"'))
                .and_then(|text| text.strip_suffix('"'))
                .and_then(|text| text.split_once(':'))
                .and_then(|(size, hash)| {
                    Some((
                        size.parse::<u64>().ok()?,
                        crate::hex::normalize_hex64(hash)?,
                    ))
                });
            let Some(parsed) = parsed else {
                return hyper_response(StatusCode::BAD_REQUEST, "invalid If-Match base");
            };
            Some(parsed)
        }
    };
    let expected_size = req
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let max_bytes = match transfer_limit() {
        Ok(limit) => limit,
        Err(error) => return hyper_response(StatusCode::SERVICE_UNAVAILABLE, error),
    };
    if expected_size.is_some_and(|size| size > max_bytes) {
        return hyper_response(StatusCode::PAYLOAD_TOO_LARGE, "too large");
    }
    static UPLOAD_BUDGET: OnceLock<UploadBudget> = OnceLock::new();
    let _reservation = match UPLOAD_BUDGET.get_or_init(UploadBudget::default).reserve(
        peer,
        expected_size.unwrap_or(max_bytes),
        Instant::now(),
    ) {
        Ok(reservation) => reservation,
        Err(error) => return hyper_response(StatusCode::TOO_MANY_REQUESTS, error),
    };
    let expected_hash = sync_core::query_param(query, "hash");
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    #[cfg(not(unix))]
    let target = full.clone();
    #[cfg(unix)]
    let root_for_stage = root.clone();
    #[cfg(unix)]
    let rel_for_stage = rel.clone();
    let expected_hash_for_worker = expected_hash.clone();
    let worker = access.spawn_blocking(move || {
        #[cfg(unix)]
        let mut staged = sync_core::StagedFile::begin_rooted(
            &root_for_stage,
            &rel_for_stage,
            max_bytes,
            expected_size,
            expected_hash_for_worker.as_deref(),
        )?;
        #[cfg(not(unix))]
        let mut staged = sync_core::StagedFile::begin(
            &target,
            max_bytes,
            expected_size,
            expected_hash_for_worker.as_deref(),
        )?;
        let mut reader = TransferReader {
            receiver,
            current: std::io::Cursor::new(Vec::new()),
            finished: false,
        };
        let mut buffer = [0u8; TRANSFER_CHUNK_BYTES];
        loop {
            let count = reader
                .read(&mut buffer)
                .map_err(sync_core::ReceiveError::Read)?;
            if count == 0 {
                break;
            }
            staged.write_chunk(&buffer[..count])?;
        }
        staged.finish()
    });
    let mut transfer_error = None;
    let mut received_bytes = 0u64;
    let admitted_bytes = expected_size.unwrap_or(max_bytes);
    let body_deadline = tokio::time::Instant::now() + transfer_timeout(admitted_bytes);
    loop {
        let Some(frame) = (match tokio::time::timeout_at(
            body_deadline.min(tokio::time::Instant::now() + REQUEST_BODY_IDLE_TIMEOUT),
            req.body_mut().frame(),
        )
        .await
        {
            Ok(frame) => frame,
            Err(_) => {
                transfer_error = Some((
                    StatusCode::REQUEST_TIMEOUT,
                    "upload body timed out".to_string(),
                ));
                break;
            }
        }) else {
            break;
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                transfer_error = Some((
                    StatusCode::BAD_REQUEST,
                    format!("could not read upload body: {error}"),
                ));
                break;
            }
        };
        if let Some(chunk) = frame.data_ref() {
            if (chunk.len() as u64) > admitted_bytes.saturating_sub(received_bytes) {
                transfer_error = Some((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "upload exceeds admitted byte budget".to_string(),
                ));
                break;
            }
            received_bytes += chunk.len() as u64;
            if sender
                .send(TransferChunk::Data(chunk.to_vec()))
                .await
                .is_err()
            {
                transfer_error = Some((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload staging worker stopped".to_string(),
                ));
                break;
            }
        }
    }
    if transfer_error.is_none() {
        let _ = sender.send(TransferChunk::End).await;
    }
    drop(sender);
    let worker_result = worker.await;
    if let Some((code, detail)) = transfer_error {
        emit_log(
            app,
            "warn",
            format!("[serve] PUT {rel} rejected — {detail}"),
        );
        return hyper_response(code, detail);
    }
    let staged = match worker_result {
        Ok(Ok(staged)) => staged,
        Ok(Err(error)) => {
            let code = receive_error_status(&error);
            return hyper_response(code, error.to_string());
        }
        Err(error) => {
            return hyper_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let size = staged.size;
    let commit_root = root.clone();
    let commit_rel = rel.clone();
    let commit_result = access
        .spawn_blocking(move || {
            let committed = match prior {
                Some((prior_size, prior_hash)) => {
                    staged.commit_replace(&commit_root, &commit_rel, prior_size, &prior_hash)
                }
                None => staged.commit(&full),
            };
            if !matches!(committed, Ok(sync_core::CommitOutcome::Unchanged)) {
                note_served_vault_change();
            }
            committed
        })
        .await;
    match commit_result {
        Ok(Ok(outcome)) => {
            emit_log(
                app,
                "info",
                format!("[serve] received {rel} ({size} bytes, {outcome:?})"),
            );
            hyper_response(StatusCode::OK, "ok")
        }
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            emit_log(
                app,
                "warn",
                format!("[serve] PUT {rel} rejected — destination has different content"),
            );
            hyper_response(
                StatusCode::CONFLICT,
                "destination exists with different content",
            )
        }
        Ok(Err(e)) => hyper_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => hyper_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) fn sync_server_config(id: &Identity) -> Result<Arc<rustls::ServerConfig>, String> {
    let certs = pem::parse_many(&id.cert_pem)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|block| block.tag() == "CERTIFICATE")
        .map(|block| CertificateDer::from(block.contents().to_vec()))
        .collect::<Vec<_>>();
    if certs.is_empty() {
        return Err("sync identity certificate missing".to_string());
    }
    let key = pem::parse_many(&id.key_pem)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|block| block.tag() == "PRIVATE KEY")
        .map(|block| PrivateKeyDer::from(PrivatePkcs8KeyDer::from(block.contents().to_vec())))
        .ok_or_else(|| "sync identity key missing".to_string())?;
    let provider = rustls::crypto::ring::default_provider();
    rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

pub(super) fn ipv6_listener(
    ip: std::net::Ipv6Addr,
    port: u16,
) -> Result<std::net::TcpListener, String> {
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))
        .map_err(|e| format!("could not create IPv6 sync listener: {e}"))?;
    socket
        .set_only_v6(true)
        .map_err(|e| format!("could not configure IPv6 sync listener: {e}"))?;
    socket
        .bind(&SocketAddr::from((ip, port)).into())
        .map_err(|e| format!("could not bind IPv6 sync listener: {e}"))?;
    socket
        .listen(128)
        .map_err(|e| format!("could not listen on IPv6: {e}"))?;
    socket
        .set_nonblocking(true)
        .map_err(|e| format!("could not configure IPv6 sync listener: {e}"))?;
    Ok(socket.into())
}

// Blocking work: run off the main (UI) thread.
#[tauri::command(async)]
pub fn sync_start(
    window: tauri::Window,
    app: tauri::AppHandle,
    port: u16,
    token: String,
    vault: String,
    bind_address: String,
) -> Result<(), String> {
    crate::require_main(window.label())?;
    let token = crate::secrets::resolve(&token)?;
    require_sync_key(&token)?;
    let bind_ip = listener_address(&bind_address)?;
    transfer_limit()?;
    let mut guard = state().lock().map_err(|e| e.to_string())?;
    let root = crate::vaultscope::require_approved(&app, &vault)?;
    if guard.as_ref().is_some_and(|server| {
        server.port == port
            && server.token == token
            && server.vault == root
            && server.bind_address == bind_ip
    }) {
        return Ok(());
    }
    if let Some(previous) = guard.take() {
        SERVER_RUNNING.store(false, Ordering::Release);
        previous.shut_down();
    }
    let id = get_identity(&app)?;
    let tls_config = sync_server_config(&id)?;
    let addr = SocketAddr::new(bind_ip, port);
    let listener = match bind_ip {
        std::net::IpAddr::V6(ip) => ipv6_listener(ip, port)?,
        std::net::IpAddr::V4(_) => std::net::TcpListener::bind(addr)
            .map_err(|e| format!("could not start TLS sync server: {e}"))?,
    };
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("could not configure TLS sync server: {e}"))?;
    let running = Arc::new(AtomicBool::new(true));
    let served_root = Arc::new(root.clone());
    let served_token = Arc::new(token.clone());
    let app_for_thread = app.clone();
    let running_for_thread = running.clone();
    let stop = Arc::new(tokio::sync::Notify::new());
    let stop_for_thread = stop.clone();
    let app_for_setup = app.clone();
    let setup = move || {
        server_runtime(listener).inspect_err(|error| {
            emit_log(&app_for_setup, "error", format!("[serve] {error}"));
        })
    };
    let serve = move |(runtime, listener): (tokio::runtime::Runtime, TcpListener)| {
        runtime.block_on(async move {
            let acceptor = TlsAcceptor::from(tls_config);
            let connection_slots = Arc::new(tokio::sync::Semaphore::new(SERVER_CONNECTION_LIMIT));
            let auth_limiter = Arc::new(AuthLimiter::default());
            let peer_slots = Arc::new(PeerSlots::default());
            let mut accept_warned = false;
            while running_for_thread.load(Ordering::Relaxed) {
                let Some(accepted) = next_connection(&listener, &stop_for_thread).await else {
                    continue;
                };
                let Some((stream, peer)) =
                    accepted_connection(accepted, &mut accept_warned, |error| {
                        emit_log(
                            &app_for_thread,
                            "warn",
                            format!("[serve] sync accept failed: {error}"),
                        );
                    })
                    .await
                else {
                    continue;
                };
                let acceptor = acceptor.clone();
                let Some(peer_slot) = PeerSlots::acquire(&peer_slots, peer.ip()) else {
                    emit_log(
                        &app_for_thread,
                        "warn",
                        "[serve] per-device connection limit reached; refused peer",
                    );
                    continue;
                };
                let slot = match connection_slots.clone().try_acquire_owned() {
                    Ok(slot) => slot,
                    Err(_) => {
                        emit_log(
                            &app_for_thread,
                            "warn",
                            "[serve] connection limit reached; refused peer",
                        );
                        continue;
                    }
                };
                let root = served_root.clone();
                let token = served_token.clone();
                let app = app_for_thread.clone();
                let auth_limiter = auth_limiter.clone();
                tokio::spawn(async move {
                    let _slot = slot;
                    let _peer_slot = peer_slot;
                    let tls =
                        match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream))
                            .await
                        {
                            Ok(Ok(tls)) => tls,
                            Err(_) => return,
                            Ok(Err(_)) => return,
                        };
                    let service = service_fn(move |req| {
                        let root = root.clone();
                        let token = token.clone();
                        let app = app.clone();
                        let auth_limiter = auth_limiter.clone();
                        async move {
                            Ok::<_, hyper::Error>(
                                handle_hyper(req, root, token, app, peer.ip(), auth_limiter).await,
                            )
                        }
                    });
                    serve_bounded(TokioIo::new(tls), service, CONNECTION_HEADER_TIMEOUT).await;
                });
            }
        });
        finish_server_runtime(runtime);
    };
    let handle = match spawn_when_ready(setup, serve, SERVER_READY_TIMEOUT) {
        Ok(handle) => handle,
        Err(error) => {
            // A late setup sees the cleared flag and serves nothing.
            running.store(false, Ordering::Relaxed);
            stop.notify_one();
            return Err(error);
        }
    };
    *guard = Some(ServerState {
        running,
        stop,
        handles: vec![handle],
        port,
        token,
        vault: root,
        bind_address: bind_ip,
    });
    SERVER_RUNNING.store(true, Ordering::Release);
    Ok(())
}

/// How long `sync_start` waits for the server thread's runtime and listener.
pub(super) const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// The server runtime and its listener. Runs on the server thread: a runtime
/// must never be dropped on the async command thread.
fn server_runtime(
    listener: std::net::TcpListener,
) -> Result<(tokio::runtime::Runtime, TcpListener), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(SERVER_WORKERS)
        .thread_name("mesa-sync-server")
        .build()
        .map_err(|error| format!("sync runtime failed: {error}"))?;
    let listener = {
        let _context = runtime.enter();
        TcpListener::from_std(listener).map_err(|error| format!("sync listen failed: {error}"))?
    };
    Ok((runtime, listener))
}

/// Run `setup` on a new thread and wait (bounded) for its result; only a
/// successful setup goes on to `serve`. The caller publishes receiving state
/// only after this returns `Ok`, so a failed start never reports receiving.
pub(super) fn spawn_when_ready<T: 'static>(
    setup: impl FnOnce() -> Result<T, String> + Send + 'static,
    serve: impl FnOnce(T) + Send + 'static,
    timeout: Duration,
) -> Result<JoinHandle<()>, String> {
    let (ready, outcome) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let handle = std::thread::spawn(move || match setup() {
        Ok(value) => {
            let _ = ready.send(Ok(()));
            serve(value);
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    });
    match outcome.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(error)) => {
            let _ = handle.join();
            Err(format!("could not start TLS sync server: {error}"))
        }
        Err(_) => Err("could not start TLS sync server: it did not become ready".into()),
    }
}

/// Bound server shutdown. Dropping a runtime waits for every blocking task
/// (a manifest walk, a staged receive) without limit; abandoned tasks finish
/// on their own threads and hold their request's vault access lease
/// (`RequestLease`) until they end.
pub(super) const SERVER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn finish_server_runtime(runtime: tokio::runtime::Runtime) {
    runtime.shutdown_timeout(SERVER_SHUTDOWN_TIMEOUT);
}

// Blocking work: run off the main (UI) thread.
#[tauri::command(async)]
pub fn sync_stop(window: tauri::Window) -> Result<(), String> {
    crate::require_main(window.label())?;
    // Hold the state lock until the old threads exit, so a concurrent start
    // cannot bind the port while the old listener still owns it. The join is
    // bounded by the server runtime shutdown timeout.
    let mut guard = state().lock().map_err(|e| e.to_string())?;
    if let Some(st) = guard.take() {
        SERVER_RUNNING.store(false, Ordering::Release);
        st.shut_down();
    }
    Ok(())
}

/// Never waits on the state lock: start/stop may hold it while joining.
#[tauri::command]
pub fn sync_status(window: tauri::Window) -> Result<bool, String> {
    crate::require_main(window.label())?;
    Ok(server_running())
}

pub(crate) fn server_running() -> bool {
    SERVER_RUNNING.load(Ordering::Acquire)
}

/// Best-effort discovery of this device's LAN IP, used to show its pairing
/// code. The UDP "connect" trick sends no packets — it just asks the OS which
/// local interface it would use to reach a public address, revealing our IP.
#[tauri::command]
pub fn sync_local_addr(window: tauri::Window) -> Result<String, String> {
    crate::require_main(window.label())?;
    local_lan_ip()
}

#[cfg(test)]
mod parser_tests {
    use super::parse_identity_request;

    #[test]
    fn hex_and_identity_parsers_reject_non_ascii_without_panicking() {
        let zeros = "0".repeat(64);
        assert_eq!(crate::hex::decode_exact::<32>(&zeros), Some([0u8; 32]));
        assert_eq!(crate::hex::decode_exact::<2>("00FF"), Some([0, 255]));
        assert_eq!(crate::hex::decode_exact::<2>("00+f"), None);
        for at in 0..66 {
            // One 3-byte character at every byte offset, total length 66 and 64.
            let mut chars: Vec<char> = "0".repeat(64).chars().collect();
            chars.insert(at.min(64), '€');
            let text: String = chars.iter().collect();
            assert_eq!(crate::hex::decode_exact::<33>(&text), None);
            assert_eq!(crate::hex::decode_exact::<32>(&text), None);
            let query = format!("pake={text}&nonce={zeros}");
            assert_eq!(parse_identity_request(&query), None);
        }
        for odd in ["", "0", "€", "0€", "€0", "ab€"] {
            assert_eq!(crate::hex::decode_exact::<1>(odd), None);
        }
        let valid = format!("pake={}&nonce={zeros}", "0".repeat(66));
        assert!(parse_identity_request(&valid).is_some());
    }

    #[test]
    fn short_id_is_character_safe() {
        assert_eq!(crate::sync::short_id("abc"), "abc");
        assert_eq!(crate::sync::short_id("€€€€€€€€€€€€€"), "€€€€€€€€€€€€");
    }

    /// Release builds abort on panic, so hostile text must never panic a parser.
    /// A fixed-seed generator mixes ASCII, multi-byte and control characters.
    #[test]
    fn parsers_never_panic_on_arbitrary_text() {
        use crate::sync_core::{is_peer_rel, query_param, safe_join, url_decode};
        let alphabet: Vec<char> = "ab09%&=+/.\\:?#\0\n €Κ😀é".chars().collect();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..20_000 {
            let length = (next() % 140) as usize;
            let text: String = (0..length)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            let _ = crate::hex::decode_exact::<33>(&text);
            let _ = crate::hex::decode_exact::<32>(&text);
            let _ = parse_identity_request(&text);
            let _ = parse_identity_request(&format!("pake={text}&nonce={text}"));
            let _ = url_decode(&text);
            let _ = query_param(&text, "rel");
            let _ = query_param(&format!("rel={text}"), "rel");
            let _ = is_peer_rel(&text);
            let _ = safe_join(std::path::Path::new("/vault"), &text);
        }
    }
}
