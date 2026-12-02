#[path = "sync_identity.rs"]
mod identity;
pub(crate) use identity::protect_private_directory_once;
pub use identity::*;
#[path = "sync_discovery.rs"]
mod discovery;
pub use discovery::*;
#[path = "sync_server.rs"]
mod server;
pub use server::*;

use crate::sync_policy::listener_address;
// Native HTTPS sync server and client with key proof, certificate pinning, and verified file transfers.
// Protected requests use a certificate-bound credential; shared keys are not sent as bearer tokens.
// Pure file/journal logic is in sync_core.rs; security limits are in docs/security.md.

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper::{
    Method as HyperMethod, Request as HyperRequest, Response as HyperResponse, StatusCode,
};
use hyper_util::rt::TokioIo;
use rcgen::CertifiedKey;
use ring::hmac;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use spake2::{Ed25519Group, Identity as PakeIdentity, Password, Spake2};
use tauri::{Emitter, Manager};
use tokio::net::TcpListener;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::TlsAcceptor;
use tokio_util::io::ReaderStream;

use crate::sync_core;
use crate::sync_core::ManifestEntry;

const LOG_EVENT: &str = "sync://log";
const PROGRESS_EVENT: &str = "sync://progress";
/// Server worker threads: enough that a slow manifest build or big file
/// transfer never blocks the rest of a sync.
const SERVER_WORKERS: usize = 4;
/// Bound TLS handshakes and HTTP connections separately from file-transfer
/// concurrency.  A peer that opens sockets and sends no request must not grow
/// a task per connection or consume all server workers.
const SERVER_CONNECTION_LIMIT: usize = 8;
/// One pooled client uses up to four transfer connections plus control calls
/// and a lingering probe or retry connection.
const PEER_CONNECTION_LIMIT: usize = 6;
/// Pre-authentication budget: an unauthenticated socket holds one of the eight
/// slots for at most the TLS handshake plus first request headers.
const CONNECTION_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECTION_LIFETIME: Duration = Duration::from_secs(60 * 60);
const CONNECTION_DRAIN: Duration = Duration::from_secs(30);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Concurrent file transfers during `sync_run`. Multiplexed over one pooled
/// client, so this is N in-flight requests over a handful of reused
/// connections — not N TLS handshakes.
const TRANSFER_CONCURRENCY: usize = 4;
const TRANSFER_QUEUE_LIMIT: usize = 8;
/// Hard cap for a single PUT body (defense against a hostile peer).
const MAX_PUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_INFLIGHT_PUT_BYTES: u64 = 256 * 1024 * 1024;
const PEER_UPLOAD_BYTES_PER_HOUR: u64 = 1024 * 1024 * 1024;

fn parse_transfer_limit(value: Option<&str>) -> Result<u64, String> {
    match value {
        None => Ok(MAX_PUT_BYTES as u64),
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|mib| (1..=256).contains(mib))
            .map(|mib| mib * 1024 * 1024)
            .ok_or_else(|| "MESA_SYNC_MAX_FILE_MIB must be an integer from 1 to 256".into()),
    }
}

fn transfer_limit() -> Result<u64, String> {
    parse_transfer_limit(std::env::var("MESA_SYNC_MAX_FILE_MIB").ok().as_deref())
}

#[derive(Default)]
struct UploadBudget {
    state: Mutex<UploadBudgetState>,
}

#[derive(Default)]
struct UploadBudgetState {
    inflight: u64,
    peers: HashMap<IpAddr, (Instant, u64)>,
}

struct UploadReservation<'a> {
    budget: &'a UploadBudget,
    bytes: u64,
}

impl UploadBudget {
    fn reserve(
        &self,
        peer: IpAddr,
        bytes: u64,
        now: Instant,
    ) -> Result<UploadReservation<'_>, &'static str> {
        let mut state = self.state.lock().map_err(|_| "upload budget unavailable")?;
        state.peers.retain(|_, (start, _)| {
            now.saturating_duration_since(*start) < Duration::from_secs(3600)
        });
        // IPv6 address rotation within a subnet cannot reset the budget.
        let peer = AuthLimiter::bucket(peer);
        if state.inflight.saturating_add(bytes) > MAX_INFLIGHT_PUT_BYTES {
            return Err("concurrent upload byte budget reached");
        }
        if !state.peers.contains_key(&peer) && state.peers.len() >= 4096 {
            return Err("upload peer budget table is full");
        }
        let usage = state.peers.entry(peer).or_insert((now, 0));
        if usage.1.saturating_add(bytes) > PEER_UPLOAD_BYTES_PER_HOUR {
            return Err("peer hourly upload budget reached");
        }
        // Charge admitted bytes even after a failed upload, bounding repeated
        // disk staging and bandwidth abuse as well as successful publication.
        usage.1 += bytes;
        state.inflight += bytes;
        Ok(UploadReservation {
            budget: self,
            bytes,
        })
    }
}

impl Drop for UploadReservation<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.budget.state.lock() {
            state.inflight = state.inflight.saturating_sub(self.bytes);
        }
    }
}
/// Activity is UI metadata, not a file-transfer channel. Keep a hostile peer
/// from making the server retain an unbounded request body.
const MAX_ACTIVITY_BYTES: usize = 1 << 20;

struct ServerState {
    running: Arc<AtomicBool>,
    /// Wakes the accept loop, which otherwise waits for a peer with no timer.
    stop: Arc<tokio::sync::Notify>,
    handles: Vec<JoinHandle<()>>,
    port: u16,
    token: String,
    vault: PathBuf,
    bind_address: std::net::IpAddr,
}

impl ServerState {
    /// Stop accepting and join the listener thread (bounded by the server
    /// runtime shutdown timeout).
    fn shut_down(self) {
        self.running.store(false, Ordering::Relaxed);
        self.stop.notify_one();
        for handle in self.handles {
            let _ = handle.join();
        }
    }
}

/// Mirrors whether `state()` holds a server, so status never waits for a
/// start/stop that holds the lock across a bounded join.
static SERVER_RUNNING: AtomicBool = AtomicBool::new(false);

fn state() -> &'static Mutex<Option<ServerState>> {
    static S: OnceLock<Mutex<Option<ServerState>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

pub(crate) fn require_sync_key(key: &str) -> Result<(), String> {
    if crate::hex::is_lowercase_hex64(key)
        && key
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            >= 16
        && key.bytes().collect::<std::collections::HashSet<_>>().len() >= 12
    {
        Ok(())
    } else {
        Err("Use a generated sync key: 64 lowercase hexadecimal characters with no repeated or short pattern. Copy the same generated key to each device.".into())
    }
}

/// Serialize manifest scans so concurrent requests share the server worker budget.
fn manifest_lock() -> &'static Mutex<()> {
    static S: OnceLock<Mutex<()>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(()))
}

/// Cooperative cancel flag for the running `sync_run`, set by `sync_cancel`.
fn cancel_flag() -> &'static AtomicBool {
    &RUN_FLAGS.cancel
}

fn cancelled() -> bool {
    RUN_FLAGS.cancelled()
}
fn cancelled_error() -> String {
    "cancelled".to_string()
}

fn cancel_notify() -> &'static tokio::sync::Notify {
    static S: OnceLock<tokio::sync::Notify> = OnceLock::new();
    S.get_or_init(tokio::sync::Notify::new)
}

/// Wait without polling: `sync_cancel` wakes all pending network and channel
/// operations immediately, while the atomic flag keeps the signal durable.
async fn wait_for_cancel() {
    loop {
        let notified = cancel_notify().notified();
        if cancelled() {
            return;
        }
        notified.await;
    }
}

/// The cancel flag is process-wide because `sync_cancel` is a Tauri command
/// shared by every renderer. Keep the engine single-flight as well: otherwise
/// a second `sync_run` would clear the first run's cancellation request, and a
/// cancel from either run could stop the other run mid-transfer.
static RUN_FLAGS: RunFlags = RunFlags::new();

/// A cancel belongs to one run: admission clears a stale one before the run
/// waits for vault access, release clears it so a later identity or manifest
/// probe is not refused, and a cancel with no run is ignored.
pub(crate) struct RunFlags {
    running: AtomicBool,
    cancel: AtomicBool,
}

impl RunFlags {
    pub(crate) const fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        }
    }

    pub(crate) fn acquire(&self) -> bool {
        let admitted = self
            .running
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        if admitted {
            self.cancel.store(false, Ordering::Release);
        }
        admitted
    }

    pub(crate) fn release(&self) {
        self.running.store(false, Ordering::Release);
        self.cancel.store(false, Ordering::Release);
    }

    /// Returns whether a run received the cancel.
    pub(crate) fn request_cancel(&self) -> bool {
        if !self.running.load(Ordering::Acquire) {
            return false;
        }
        self.cancel.store(true, Ordering::Release);
        // A run that ended between the two loads already cleared its flag.
        if !self.running.load(Ordering::Acquire) {
            self.cancel.store(false, Ordering::Release);
            return false;
        }
        true
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

pub(crate) struct SyncRunGuard;

impl SyncRunGuard {
    pub(crate) fn acquire() -> Result<Self, String> {
        if RUN_FLAGS.acquire() {
            Ok(Self)
        } else {
            Err("sync already in progress — wait for it to finish or cancel it".to_string())
        }
    }
}

impl Drop for SyncRunGuard {
    fn drop(&mut self) {
        RUN_FLAGS.release();
    }
}

// Stage logs and latest progress through one flusher. Wait without polling when idle;
// force-drain at sync completion.

/// Coalescing window. ~2 frames — a progress bar and a scrolling console cannot
/// show more than this, and a full-vault transfer collapses to one event per
/// window instead of one per file.
const SYNC_EVENT_FLUSH_MS: u64 = 33;

/// One console line, serialized to the exact `{ ts, level, msg }` shape
/// `SyncLogEntry` in `src/lib/sync.ts` expects. `sync://log` now carries a JSON
/// ARRAY of these (a batch); the frontend accepts a lone object too.
#[derive(Serialize)]
struct SyncLogLine {
    ts: u64,
    level: String,
    msg: String,
}

/// Pending events awaiting the next flush. Pure (no `AppHandle`) so its drain
/// semantics are unit-testable without a live Tauri app.
struct SyncOutbox {
    logs: Vec<SyncLogLine>,
    progress: Option<serde_json::Value>,
    /// Set by `flush_sync_events` to force an immediate drain (sync finished).
    flush_now: bool,
}

impl SyncOutbox {
    fn new() -> Self {
        SyncOutbox {
            logs: Vec::new(),
            progress: None,
            flush_now: false,
        }
    }

    fn has_pending(&self) -> bool {
        !self.logs.is_empty() || self.progress.is_some()
    }

    /// Take everything staged, in order (logs) / latest-wins (progress), and
    /// clear the immediate-drain request.
    fn drain(&mut self) -> (Vec<SyncLogLine>, Option<serde_json::Value>) {
        self.flush_now = false;
        (std::mem::take(&mut self.logs), self.progress.take())
    }
}

struct SyncEmitter {
    app: tauri::AppHandle,
    state: Mutex<SyncOutbox>,
    cv: Condvar,
}

/// The process-global emitter, spawned once on first use. The flusher thread is
/// a daemon that blocks on the condvar; it is intentionally never joined (like
/// the terminal flushers) — it holds no vault handle or child process, so the
/// process exit reclaims it.
fn sync_emitter(app: &tauri::AppHandle) -> Arc<SyncEmitter> {
    static E: OnceLock<Arc<SyncEmitter>> = OnceLock::new();
    E.get_or_init(|| {
        let emitter = Arc::new(SyncEmitter {
            app: app.clone(),
            state: Mutex::new(SyncOutbox::new()),
            cv: Condvar::new(),
        });
        let flusher = emitter.clone();
        let _ = std::thread::Builder::new()
            .name("mesa-sync-emitter".into())
            .spawn(move || sync_flusher_loop(&flusher));
        emitter
    })
    .clone()
}

fn sync_flusher_loop(e: &SyncEmitter) {
    loop {
        let (logs, progress) = {
            let mut st = e.state.lock().unwrap_or_else(PoisonError::into_inner);
            // Zero-cost sleep until a caller stages the first item of a burst.
            while !st.has_pending() && !st.flush_now {
                st = e.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
            // Early notifications do not end the coalescing window; only the fixed deadline or flush_now does.
            let deadline = Instant::now() + Duration::from_millis(SYNC_EVENT_FLUSH_MS);
            while !st.flush_now {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, timed) =
                    e.cv.wait_timeout(st, deadline - now)
                        .unwrap_or_else(PoisonError::into_inner);
                st = guard;
                if timed.timed_out() {
                    break;
                }
            }
            st.drain()
        };
        if !logs.is_empty() {
            let _ = e.app.emit(LOG_EVENT, &logs);
        }
        if let Some(progress) = progress {
            let _ = e.app.emit(PROGRESS_EVENT, progress);
        }
    }
}

/// First 12 characters of an identifier, safe for any UTF-8 input.
fn short_id(value: &str) -> &str {
    value
        .char_indices()
        .nth(12)
        .map_or(value, |(end, _)| &value[..end])
}

fn emit_log(app: &tauri::AppHandle, level: &str, msg: impl Into<String>) {
    let e = sync_emitter(app);
    {
        let mut st = e.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.logs.push(SyncLogLine {
            ts: sync_core::now_ms(),
            level: level.to_string(),
            msg: msg.into(),
        });
    }
    e.cv.notify_one();
}

fn emit_progress(app: &tauri::AppHandle, phase: &str, done: usize, total: usize, rel: &str) {
    let e = sync_emitter(app);
    {
        let mut st = e.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.progress =
            Some(serde_json::json!({ "phase": phase, "done": done, "total": total, "rel": rel }));
    }
    e.cv.notify_one();
}

/// Force the coalescer to drain now instead of waiting out the flush window.
/// Called at the end of a sync so the final report line and "done" progress are
/// not delayed. Anything staged is always drained within one window regardless,
/// so this is a latency optimization, never a correctness requirement.
fn flush_sync_events(app: &tauri::AppHandle) {
    let e = sync_emitter(app);
    {
        let mut st = e.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.flush_now = true;
    }
    e.cv.notify_one();
}

// === Misc helpers =========================================================

/// Best-effort LAN IP detection. The UDP "connect" trick sends no packets; it
/// asks the OS which local interface it would use for an outbound route.
fn local_lan_ip() -> Result<String, String> {
    use std::net::UdpSocket;
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.connect("8.8.8.8:80").map_err(|e| e.to_string())?;
    let ip = sock.local_addr().map_err(|e| e.to_string())?.ip();
    Ok(ip.to_string())
}

// Verify TLS signatures and a supplied leaf-certificate fingerprint.
// With no pin, record the observed fingerprint for the key-proof exchange.

#[derive(Debug)]
struct PinnedServerCert {
    expected: Option<String>,
    observed: Arc<Mutex<Option<String>>>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl rustls::client::danger::ServerCertVerifier for PinnedServerCert {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fp = crate::hex::sha256_hex(end_entity.as_ref());
        if let Ok(mut slot) = self.observed.lock() {
            *slot = Some(fp.clone());
        }
        if let Some(expected) = &self.expected {
            if !expected.eq_ignore_ascii_case(&fp) {
                return Err(rustls::Error::General(
                    "sync certificate fingerprint mismatch".to_string(),
                ));
            }
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Build a reqwest client that pins `expected` (or records the observed
/// fingerprint into `observed` when `expected` is None). One client is reused
/// for a whole sync: it pools connections, so hundreds of transfers ride a
/// handful of TLS handshakes instead of one each. The client itself sets no
/// read timeout: reqwest starts that timer when a request is sent and does
/// not reset it until the reply begins, which would cap every upload and
/// every wait for a peer that is still working. Each request carries a total
/// timeout instead, and transfers add `TRANSFER_STALL_TIMEOUT`.
fn build_pinned_client(
    expected: Option<String>,
    observed: Arc<Mutex<Option<String>>>,
) -> Result<reqwest::Client, String> {
    let provider = rustls::crypto::ring::default_provider();
    let algs = provider.signature_verification_algorithms;
    let verifier = PinnedServerCert {
        expected,
        observed,
        algs,
    };
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .redirect(reqwest::redirect::Policy::none())
        // Peers are direct LAN addresses; a system proxy must not see sync traffic.
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())
}

/// Longest a file transfer may make no progress: no reply to a download
/// request, no chunk received, or no chunk taken for sending. Catches a
/// stalled peer without capping a large transfer. Once a whole upload has
/// been handed over, the peer still verifies and commits it before it
/// replies; that wait is bounded by the request's size-scaled total timeout.
const TRANSFER_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSFER_STALLED: &str = "Timed out reaching that device.";

/// How far an upload has got: when the connection last took bytes, and how
/// many it has taken.
#[derive(Clone)]
struct UploadProgress(Arc<Mutex<(Instant, u64)>>);

impl UploadProgress {
    fn start() -> Self {
        Self(Arc::new(Mutex::new((Instant::now(), 0))))
    }

    fn mark(&self, bytes: u64) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = (Instant::now(), state.1.saturating_add(bytes));
    }

    /// Time since the connection last took bytes, and the bytes taken so far.
    fn state(&self) -> (Duration, u64) {
        let state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.0.elapsed(), state.1)
    }
}

/// What the upload watchdog does next.
#[derive(Debug, PartialEq)]
enum StallCheck {
    /// No bytes moved for the whole limit.
    Stalled,
    /// Look again after this long: the earliest moment that could be a stall.
    Wait(Duration),
    /// All `total` bytes were taken; only the total timeout applies now.
    BodySent,
}

fn stall_check(idle: Duration, sent: u64, total: u64, limit: Duration) -> StallCheck {
    if sent >= total {
        StallCheck::BodySent
    } else if idle >= limit {
        StallCheck::Stalled
    } else {
        StallCheck::Wait(limit - idle)
    }
}

/// Resolves once an upload of `total` bytes has moved nothing for `limit`
/// while its body is still being sent. The request's total timeout ends the
/// transfer, and with it this wait, in every case.
async fn upload_stalled(progress: &UploadProgress, total: u64, limit: Duration) {
    loop {
        let (idle, sent) = progress.state();
        match stall_check(idle, sent, total, limit) {
            StallCheck::Stalled => return,
            StallCheck::Wait(wait) => tokio::time::sleep(wait).await,
            StallCheck::BodySent => return std::future::pending().await,
        }
    }
}

/// A file body that marks `progress` each time the connection takes a chunk.
fn upload_body(file: std::fs::File, progress: &UploadProgress) -> reqwest::Body {
    let progress = progress.clone();
    reqwest::Body::wrap_stream(ReaderStream::new(tokio::fs::File::from_std(file)).inspect(
        move |chunk| {
            if let Ok(bytes) = chunk {
                progress.mark(bytes.len() as u64);
            }
        },
    ))
}

/// Send an upload of `total` bytes, failing once its body makes no progress
/// for `stall`.
async fn send_upload(
    request: reqwest::RequestBuilder,
    progress: &UploadProgress,
    total: u64,
    stall: Duration,
) -> Result<reqwest::Response, String> {
    tokio::select! {
        _ = wait_for_cancel() => Err(cancelled_error()),
        _ = upload_stalled(progress, total, stall) => Err(TRANSFER_STALLED.to_string()),
        result = request.send() => result.map_err(friendly_err),
    }
}

/// Total per-request timeout, scaled by expected size so huge files on slow
/// links aren't killed while tiny manifests still fail fast.
fn transfer_timeout(size: u64) -> Duration {
    Duration::from_secs(60 + size / (256 * 1024)) // 60s + 1s per 256 KiB
}

/// Upper bound for one journal delivery, which includes the peer applying
/// every operation before it replies.
const JOURNAL_DELIVERY_MAX: Duration = Duration::from_secs(30 * 60);
/// Headroom per delivered operation: the peer hashes and moves a file for each.
const JOURNAL_DELIVERY_PER_OPERATION: Duration = Duration::from_millis(50);

/// Total timeout for delivering a journal of `body_bytes` holding
/// `operations`: the upload, the peer's apply, capped.
fn journal_delivery_timeout(body_bytes: usize, operations: usize) -> Duration {
    let operations = u32::try_from(operations).unwrap_or(u32::MAX);
    transfer_timeout(body_bytes as u64)
        .saturating_add(JOURNAL_DELIVERY_PER_OPERATION.saturating_mul(operations))
        .min(JOURNAL_DELIVERY_MAX)
}

/// Turn a reqwest error into a short, human-readable sync failure message.
fn friendly_err(e: reqwest::Error) -> String {
    let detail = format!("{e:?}");
    if detail.contains("fingerprint mismatch") {
        return "This device's security certificate changed — sync refused to protect you. If you reinstalled Mesa on it, remove and re-add the device.".to_string();
    }
    if e.is_connect() {
        return "Couldn't reach that device. Check it's on and receiving.".to_string();
    }
    if e.is_timeout() {
        return "Timed out reaching that device.".to_string();
    }
    e.to_string()
}

#[derive(Deserialize)]
struct ManifestBody {
    files: Vec<ManifestEntry>,
    #[serde(rename = "journalVersion")]
    journal_version: u32,
    #[serde(rename = "syncProtocolVersion")]
    sync_protocol_version: u32,
}

#[derive(Serialize)]
pub struct ManifestResult {
    pub fingerprint: String,
    /// File count and total size only: the probe shows two numbers, and the
    /// full list would cross the bridge and be parsed on the UI thread.
    pub files: usize,
    pub bytes: u64,
}

impl ManifestResult {
    fn summarize(fingerprint: String, files: &[ManifestEntry]) -> Self {
        Self {
            fingerprint,
            files: files.len(),
            bytes: files
                .iter()
                .fold(0u64, |sum, entry| sum.saturating_add(entry.size)),
        }
    }
}

fn take_fingerprint(observed: &Arc<Mutex<Option<String>>>) -> String {
    observed
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default()
}

/// Normalize an optional pin to bare lowercase hex. Only an absent or blank
/// pin means trust-on-first-use; anything else must be a full SHA-256.
fn normalize_pin(pin: Option<String>) -> Result<Option<String>, String> {
    let Some(pin) = pin.filter(|pin| !pin.trim().is_empty()) else {
        return Ok(None);
    };
    let mut hex = String::with_capacity(64);
    for ch in pin.chars() {
        if ch.is_ascii_hexdigit() {
            hex.push(ch.to_ascii_lowercase());
        } else if !matches!(ch, ':' | '-' | ' ') {
            return Err("Device fingerprint is not a valid SHA-256 fingerprint.".into());
        }
    }
    if hex.len() == 64 {
        Ok(Some(hex))
    } else {
        Err("Device fingerprint is not a valid SHA-256 fingerprint.".into())
    }
}

async fn establish_sync_credential(
    base: &str,
    key: &str,
    pin: Option<String>,
) -> Result<(reqwest::Client, String, String), String> {
    let observed = Arc::new(Mutex::new(None));
    let probe = build_pinned_client(pin, observed.clone())?;
    let challenge = nonce()?;
    let (exchange, message) = Spake2::<Ed25519Group>::start_a(
        &Password::new(key.as_bytes()),
        &PakeIdentity::new(b"mesa-sync-client-v3"),
        &PakeIdentity::new(b"mesa-sync-server-v3"),
    );
    let url = format!(
        "{}/sync/identity?pake={}&nonce={}",
        base.trim_end_matches('/'),
        hex_bytes(&message),
        hex_bytes(&challenge)
    );
    let response = tokio::select! {
        _ = wait_for_cancel() => return Err(cancelled_error()),
        result = probe.get(&url).timeout(Duration::from_secs(30)).send() => result.map_err(friendly_err)?,
    };
    if !response.status().is_success() {
        return Err("Peer does not support certificate-bound sync authentication. Update Mesa on both devices.".into());
    }
    let fingerprint = take_fingerprint(&observed);
    if fingerprint.len() != 64 {
        return Err("Peer TLS identity was not available.".into());
    }
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| "Peer does not know this sync key".to_string())?;
        if body.len().saturating_add(chunk.len()) > 4096 {
            return Err("Peer does not know this sync key".into());
        }
        body.extend_from_slice(&chunk);
    }
    let identity: IdentityProof = serde_json::from_slice(&body)
        .map_err(|_| "Peer does not know this sync key".to_string())?;
    let proof = crate::hex::decode_exact::<32>(&identity.proof)
        .ok_or_else(|| "Peer does not know this sync key".to_string())?;
    let message =
        crate::hex::decode_exact::<33>(&identity.message).ok_or("invalid peer key exchange")?;
    let session = exchange
        .finish(&message)
        .map_err(|_| "invalid peer key exchange")?;
    if !verify_server_proof(&hex_bytes(&session), &challenge, &fingerprint, &proof) {
        return Err("Peer does not know this sync key".into());
    }
    // A fresh client enforces this exact fingerprint on every authenticated
    // connection, including reconnects and redirects.
    let client = build_pinned_client(Some(fingerprint.clone()), Arc::new(Mutex::new(None)))?;
    Ok((
        client,
        scoped_sync_credential(key, &fingerprint),
        fingerprint,
    ))
}

async fn fetch_manifest_with(
    client: &reqwest::Client,
    base: &str,
    token: &str,
) -> Result<ManifestBody, String> {
    let url = format!("{}/sync/manifest", base.trim_end_matches('/'));
    if cancelled() {
        return Err(cancelled_error());
    }
    let request = client
        .get(&url)
        .bearer_auth(token)
        .timeout(Duration::from_secs(300));
    let res = tokio::select! {
        _ = wait_for_cancel() => return Err(cancelled_error()),
        result = request.send() => result.map_err(friendly_err)?,
    };
    let status = res.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err("Sync key doesn't match that device.".to_string());
    }
    if !status.is_success() {
        return Err(format!("Device responded {}.", status.as_u16()));
    }
    let bytes = read_capped(res, MAX_MANIFEST_WIRE_BYTES, "Peer manifest").await?;
    let mut body: ManifestBody = serde_json::from_slice(&bytes)
        .map_err(|_| "That address isn't sharing a Mesa vault.".to_string())?;
    accept_remote_manifest(&mut body.files)?;
    Ok(body)
}

/// Older peers still list Windows shell files; skip those entries (never a
/// download or a deletion) and validate the rest.
fn accept_remote_manifest(files: &mut Vec<ManifestEntry>) -> Result<(), String> {
    files.retain(|file| !sync_core::is_retired_shell_rel(&file.rel));
    validate_remote_manifest(files)
}

const MAX_MANIFEST_FILES: usize = 1_000_000;
const MAX_MANIFEST_REL_BYTES: usize = sync_core::MAX_PEER_REL_BYTES;
fn validate_remote_manifest(files: &[ManifestEntry]) -> Result<(), String> {
    if files.len() > MAX_MANIFEST_FILES {
        return Err("Peer manifest contains too many files".into());
    }
    let mut paths = std::collections::HashSet::with_capacity(files.len());
    for file in files {
        if file.rel.len() > MAX_MANIFEST_REL_BYTES
            || !sync_core::is_peer_rel(&file.rel)
            || !crate::hex::is_lowercase_hex64(&file.hash)
            || !paths.insert(&file.rel)
        {
            return Err("Peer manifest contains an invalid or duplicate file entry".into());
        }
    }
    Ok(())
}

/// Largest manifest a peer may send (about a million files).
const MAX_MANIFEST_WIRE_BYTES: usize = 256 * 1024 * 1024;

/// Read a response body without ever holding more than `limit` bytes.
async fn read_capped(
    mut response: reqwest::Response,
    limit: usize,
    what: &str,
) -> Result<Vec<u8>, String> {
    let too_large = || {
        format!(
            "{what} exceeds the {} MiB exchange limit",
            limit / (1024 * 1024)
        )
    };
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            _ = wait_for_cancel() => return Err(cancelled_error()),
            result = response.chunk() => result.map_err(|error| error.to_string())?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn read_journal_response(
    response: reqwest::Response,
) -> Result<sync_core::SyncJournal, String> {
    let body = read_capped(response, sync_core::MAX_JOURNAL_WIRE_BYTES, "Peer journal").await?;
    let mut journal = serde_json::from_slice(&body)
        .map_err(|_| "Peer returned an invalid sync journal".to_string())?;
    sync_core::accept_peer_journal(&mut journal, "peer journal")
        .map_err(|error| error.to_string())?;
    Ok(journal)
}

async fn fetch_journal_with(
    client: &reqwest::Client,
    base: &str,
    token: &str,
) -> Result<sync_core::SyncJournal, String> {
    let url = format!("{}/sync/journal", base.trim_end_matches('/'));
    let response = tokio::select! {
        _ = wait_for_cancel() => return Err(cancelled_error()),
        result = client.get(&url).bearer_auth(token).timeout(Duration::from_secs(30)).send() => result.map_err(friendly_err)?,
    };
    if !response.status().is_success() {
        return Err(format!(
            "Journal request failed ({}). Sync stopped before file transfers.",
            response.status().as_u16()
        ));
    }
    read_journal_response(response).await
}

/// Deliver locally generated delete/rename intent before taking the final
/// remote manifest. The receiver applies matching operations and returns its
/// journal.
async fn deliver_journal_with(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    journal: &sync_core::SyncJournal,
    sender_fingerprint: &str,
) -> Result<sync_core::SyncJournal, String> {
    let body = sync_core::journal_wire_bytes(journal).map_err(|error| error.to_string())?;
    let timeout = journal_delivery_timeout(body.len(), journal.operations.len());
    let url = format!("{}/sync/journal", base.trim_end_matches('/'));
    let response = tokio::select! {
        _ = wait_for_cancel() => return Err(cancelled_error()),
        result = client.put(&url).bearer_auth(token).header("x-mesa-fingerprint", sender_fingerprint).header(reqwest::header::CONTENT_TYPE, "application/json").body(body).timeout(timeout).send() => result.map_err(friendly_err)?,
    };
    if !response.status().is_success() {
        return Err(format!(
            "journal delivery returned {}",
            response.status().as_u16()
        ));
    }
    read_journal_response(response).await
}

#[tauri::command]
pub async fn sync_retire_peer(
    window: tauri::Window,
    app: tauri::AppHandle,
    root: String,
    fingerprints: Vec<String>,
) -> Result<(), String> {
    crate::require_main(window.label())?;
    let root = crate::vaultscope::require_approved(&app, &root)?;
    run_blocking(move || {
        sync_core::retire_journal_peers(&root, &fingerprints).map_err(|error| error.to_string())
    })
    .await
}

/// GET the remote manifest over pinned TLS. Returns the peer's cert fingerprint
/// (so the caller can trust-on-first-use) plus the vault's file count and size. Used by the
/// "Open shared vault" probe; `sync_run` fetches its own manifest.
#[tauri::command]
pub async fn sync_fetch_manifest(
    window: tauri::Window,
    base: String,
    token: String,
    pin: Option<String>,
) -> Result<ManifestResult, String> {
    crate::require_main(window.label())?;
    let token = crate::secrets::resolve_async(token).await?;
    require_sync_key(&token)?;
    let (client, credential, fingerprint) =
        establish_sync_credential(&base, &token, normalize_pin(pin)?).await?;
    let manifest = fetch_manifest_with(&client, &base, &credential).await?;
    if manifest.journal_version != sync_core::JOURNAL_VERSION
        || manifest.sync_protocol_version != sync_core::SYNC_PROTOCOL_VERSION
    {
        return Err(
            "Peer uses an unsupported sync protocol. Update Mesa before pairing.".to_string(),
        );
    }
    Ok(ManifestResult::summarize(fingerprint, &manifest.files))
}

// === The sync engine ======================================================

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncFailureItem {
    pub rel: String,
    /// Matches `SyncFailure.op` in `src/lib/sync.ts`.
    pub op: String,
    pub error: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub fingerprint: String,
    pub pulled: u32,
    pub pushed: u32,
    pub conflicts: u32,
    pub up_to_date: u32,
    pub failed: Vec<SyncFailureItem>,
    pub bytes_pulled: u64,
    pub bytes_pushed: u64,
    pub total_local: u32,
    pub total_remote: u32,
    pub duration_ms: u64,
    pub cancelled: bool,
}

fn cancelled_report(started: Instant) -> SyncReport {
    SyncReport {
        fingerprint: String::new(),
        pulled: 0,
        pushed: 0,
        conflicts: 0,
        up_to_date: 0,
        failed: Vec::new(),
        bytes_pulled: 0,
        bytes_pushed: 0,
        total_local: 0,
        total_remote: 0,
        duration_ms: started.elapsed().as_millis() as u64,
        cancelled: true,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Pull,
    PullReplace,
    Push,
    PushReplace,
    Conflict,
}

impl Op {
    fn name(self) -> &'static str {
        match self {
            Op::Pull => "pull",
            Op::PullReplace => "pull update",
            Op::Push => "push",
            Op::PushReplace => "push update",
            Op::Conflict => "conflict",
        }
    }
}

struct Job {
    op: Op,
    rel: String,
    /// Where a pulled file lands, vault-relative (differs from `rel` for
    /// conflict copies).
    dest_rel: String,
    /// Expected size (remote size for pulls, local for pushes) — sizes the
    /// timeout.
    size: u64,
    /// Expected content hash for pulls/conflicts; verified before writing.
    hash: String,
    /// Shared prior bytes required for a conditional replacement.
    prior: Option<(u64, String)>,
}

struct JobOutcome {
    op: Op,
    rel: String,
    bytes: u64,
    result: Result<JobSuccess, String>,
}

fn retry_allows(retry: Option<&std::collections::HashSet<String>>, rel: &str) -> bool {
    retry.is_none_or(|rels| rels.contains(rel))
}

struct JobSuccess {
    detail: String,
    /// False when a racing/retried create found identical bytes already in
    /// place. Reports must not count that as a newly created conflict copy.
    changed: bool,
}

async fn run_job(
    client: reqwest::Client,
    base: String,
    token: String,
    root: PathBuf,
    job: Job,
) -> JobOutcome {
    if cancelled() {
        return JobOutcome {
            op: job.op,
            rel: job.rel,
            bytes: 0,
            result: Err(cancelled_error()),
        };
    }
    // One retry on any failure: transient LAN hiccups and "file changed while
    // hashing" races both deserve a second chance before being reported.
    let first = run_job_once(&client, &base, &token, &root, &job).await;
    let result = match first {
        Ok(success) => Ok(success),
        Err(first_err) => {
            tokio::select! {
                _ = wait_for_cancel() => return JobOutcome { op: job.op, rel: job.rel, bytes: 0, result: Err(cancelled_error()) },
                _ = tokio::time::sleep(Duration::from_millis(300)) => {},
            }
            match run_job_once(&client, &base, &token, &root, &job).await {
                Ok(mut success) => {
                    success.detail = format!("{} (after retry: {first_err})", success.detail);
                    Ok(success)
                }
                Err(second_err) => Err(second_err),
            }
        }
    };
    JobOutcome {
        op: job.op,
        rel: job.rel,
        bytes: job.size,
        result,
    }
}

const TRANSFER_CHUNK_BYTES: usize = 64 * 1024;

/// Explicit EOF is required: dropping/cancelling the producer must never make
/// a partial network receive look complete to the blocking disk worker.
enum TransferChunk {
    Data(Vec<u8>),
    End,
}

struct TransferReader {
    receiver: tokio::sync::mpsc::Receiver<TransferChunk>,
    current: std::io::Cursor<Vec<u8>>,
    finished: bool,
}

impl Read for TransferReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.current.read(output)?;
            if count > 0 || self.finished {
                return Ok(count);
            }
            match self.receiver.blocking_recv() {
                Some(TransferChunk::Data(bytes)) => self.current = std::io::Cursor::new(bytes),
                Some(TransferChunk::End) => self.finished = true,
                None => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "network transfer interrupted",
                    ))
                }
            }
        }
    }
}

async fn receive_response(
    mut response: reqwest::Response,
    target: PathBuf,
    #[cfg(unix)] rooted: Option<(PathBuf, String)>,
    size: u64,
    hash: String,
) -> Result<sync_core::StagedFile, String> {
    if response
        .content_length()
        .is_some_and(|length| length != size)
    {
        return Err(format!(
            "content size mismatch before transfer (expected {size}, got {:?})",
            response.content_length()
        ));
    }
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    let worker = tokio::task::spawn_blocking(move || {
        let reader = TransferReader {
            receiver,
            current: std::io::Cursor::new(Vec::new()),
            finished: false,
        };
        #[cfg(unix)]
        if let Some((root, rel)) = rooted {
            return sync_core::StagedFile::receive_rooted(
                &root,
                &rel,
                reader,
                size,
                Some(size),
                Some(&hash),
            );
        }
        sync_core::StagedFile::receive(&target, reader, size, Some(size), Some(&hash))
    });
    let transfer = async {
        let mut received = 0u64;
        loop {
            let next = tokio::select! {
                _ = wait_for_cancel() => return Err(cancelled_error()),
                result = tokio::time::timeout(TRANSFER_STALL_TIMEOUT, response.chunk()) => result
                    .map_err(|_| TRANSFER_STALLED.to_string())?
                    .map_err(|e| e.to_string())?,
            };
            let Some(bytes) = next else { break };
            if bytes.len() as u64 > size.saturating_sub(received) {
                return Err(format!("transfer exceeds manifest size of {size} bytes"));
            }
            received += bytes.len() as u64;
            for chunk in bytes.chunks(TRANSFER_CHUNK_BYTES) {
                tokio::select! {
                    _ = wait_for_cancel() => return Err(cancelled_error()),
                    result = sender.send(TransferChunk::Data(chunk.to_vec())) => result.map_err(|_| "staging worker stopped".to_string())?,
                }
            }
        }
        sender
            .send(TransferChunk::End)
            .await
            .map_err(|_| "staging worker stopped".to_string())?;
        Ok::<_, String>(())
    }
    .await;
    drop(sender);
    let staged = worker.await.map_err(|e| e.to_string())?;
    // Keep the network error when it stopped an otherwise healthy worker.
    // Disk/hash errors remain useful when the worker stopped the producer.
    if let Err(error) = transfer {
        if error != "staging worker stopped" {
            return Err(error);
        }
    }
    staged.map_err(|e| e.to_string())
}

#[cfg(any(test, not(unix)))]
fn open_upload(path: &Path) -> std::io::Result<(std::fs::File, u64, String)> {
    open_upload_handle(sync_core::open_file_no_follow(path)?)
}

fn transfer_limit_error(max_bytes: u64) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!(
            "file exceeds the {} MiB sync transfer limit",
            max_bytes / (1024 * 1024)
        ),
    )
}

fn open_upload_handle(mut file: std::fs::File) -> std::io::Result<(std::fs::File, u64, String)> {
    use std::io::Seek;
    let max_bytes = transfer_limit().map_err(std::io::Error::other)?;
    if file.metadata()?.len() > max_bytes {
        return Err(transfer_limit_error(max_bytes));
    }
    // One byte past the limit shows a file that grew after the size check.
    let (n, digest) = sync_core::hash_reader((&file).take(max_bytes.saturating_add(1)))?;
    if n > max_bytes {
        return Err(transfer_limit_error(max_bytes));
    }
    file.rewind()?;
    Ok((file, n, crate::hex::encode(&digest)))
}

async fn run_job_once(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    root: &Path,
    job: &Job,
) -> Result<JobSuccess, String> {
    let max_bytes = transfer_limit()?;
    if job.size > max_bytes {
        return Err(format!(
            "file exceeds the configured sync limit of {max_bytes} bytes"
        ));
    }
    let url = format!("{}/sync/file", base.trim_end_matches('/'));
    match job.op {
        Op::Pull | Op::PullReplace | Op::Conflict => {
            let request = client
                .get(&url)
                .query(&[("rel", job.rel.as_str())])
                .bearer_auth(token)
                .timeout(transfer_timeout(job.size));
            let res = tokio::select! {
                _ = wait_for_cancel() => return Err(cancelled_error()),
                result = tokio::time::timeout(TRANSFER_STALL_TIMEOUT, request.send()) => result
                    .map_err(|_| TRANSFER_STALLED.to_string())?
                    .map_err(friendly_err)?,
            };
            if !res.status().is_success() {
                return Err(format!("device responded {}", res.status().as_u16()));
            }
            let dest = sync_core::safe_join_confined(root, &job.dest_rel)
                .ok_or_else(|| format!("unsafe destination path {:?}", job.dest_rel))?;
            let staged = receive_response(
                res,
                dest.clone(),
                #[cfg(unix)]
                Some((root.to_path_buf(), job.dest_rel.clone())),
                job.size,
                job.hash.clone(),
            )
            .await?;
            let n = staged.size;
            let root = root.to_path_buf();
            let base_dest = job.dest_rel.clone();
            let op = job.op;
            let prior = job.prior.clone();
            let (outcome, landed_rel) = tokio::task::spawn_blocking(move || {
                if op == Op::Conflict {
                    staged.commit_conflict(&root, &base_dest)
                } else if op == Op::PullReplace {
                    let (size, hash) = prior.as_ref().ok_or_else(|| {
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing edit base")
                    })?;
                    staged
                        .commit_replace(&root, &base_dest, *size, hash)
                        .map(|outcome| (outcome, base_dest))
                } else {
                    let outcome = staged.commit(&dest)?;
                    Ok((outcome, base_dest))
                }
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("write failed: {e}"))?;
            Ok(JobSuccess {
                detail: format!("{} bytes, verified at {} ({outcome:?})", n, landed_rel),
                changed: outcome == sync_core::CommitOutcome::Created,
            })
        }
        Op::Push | Op::PushReplace => {
            if cancelled() {
                return Err(cancelled_error());
            }
            let src = sync_core::safe_join_confined(root, &job.rel)
                .ok_or_else(|| format!("unsafe source path {:?}", job.rel))?;
            #[cfg(unix)]
            let _ = &src;
            // Hash and rewind the same open handle off the async runtime.
            // The receiver verifies that the bytes sent still match this hash;
            // a concurrent edit fails safely and enters the existing retry path.
            #[cfg(unix)]
            let root_for_read = root.to_path_buf();
            #[cfg(unix)]
            let rel_for_read = job.rel.clone();
            let (file, n, hash) = tokio::task::spawn_blocking(move || {
                #[cfg(unix)]
                {
                    open_upload_handle(
                        sync_core::RootedTarget::resolve(&root_for_read, &rel_for_read, false)?
                            .open_read()?,
                    )
                }
                #[cfg(not(unix))]
                {
                    open_upload(&src)
                }
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("read failed: {e}"))?;
            let progress = UploadProgress::start();
            let mut request = client
                .put(&url)
                .query(&[("rel", job.rel.as_str()), ("hash", hash.as_str())])
                .bearer_auth(token)
                .timeout(transfer_timeout(n))
                .header(reqwest::header::CONTENT_LENGTH, n)
                .body(upload_body(file, &progress));
            if job.op == Op::PushReplace {
                let (size, hash) = job.prior.as_ref().ok_or("missing edit base")?;
                request = request.header(reqwest::header::IF_MATCH, format!("\"{size}:{hash}\""));
            }
            let res = send_upload(request, &progress, n, TRANSFER_STALL_TIMEOUT).await?;
            if !res.status().is_success() {
                return Err(format!("device responded {}", res.status().as_u16()));
            }
            Ok(JobSuccess {
                detail: format!("{} bytes, hash-checked by receiver", n),
                changed: true,
            })
        }
    }
}

/// Cancel the in-flight `sync_run` after the transfers already in the air.
#[tauri::command]
pub fn sync_cancel(window: tauri::Window) -> Result<(), String> {
    crate::require_main(window.label())?;
    if RUN_FLAGS.request_cancel() {
        cancel_notify().notify_waiters();
    }
    Ok(())
}

/// Runs blocking journal, identity or hashing work on the blocking pool, so a
/// sync never stalls the shared async runtime workers.
async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

async fn bind_peer_journal(
    root: PathBuf,
    fingerprint: String,
    device: String,
) -> Result<(), String> {
    run_blocking(move || {
        sync_core::bind_journal_peer(&root, &fingerprint, &device, true)
            .map_err(|error| error.to_string())
    })
    .await
}

async fn load_peer_base(
    root: PathBuf,
    fingerprint: String,
) -> Result<Vec<sync_core::JournalEntry>, String> {
    run_blocking(move || {
        sync_core::peer_baseline(&root, &fingerprint)
            .map_err(|error| format!("could not load peer sync base: {error}"))
    })
    .await
}

async fn store_peer_base(
    root: PathBuf,
    fingerprint: String,
    common: Vec<sync_core::JournalEntry>,
) -> Result<(), String> {
    run_blocking(move || {
        sync_core::save_peer_baseline(&root, &fingerprint, common)
            .map_err(|error| format!("could not save sync base: {error}"))
    })
    .await
}

/// Run one native sync with fresh manifests, journal reconciliation, bounded transfers, and final verification.
// Tauri passes each IPC argument as its own parameter.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn sync_run(
    window: tauri::Window,
    app: tauri::AppHandle,
    root: String,
    base: String,
    token: String,
    pin: Option<String>,
    retry: Option<Vec<String>>,
    peer_name: Option<String>,
) -> Result<SyncReport, String> {
    crate::require_main(window.label())?;
    let token = crate::secrets::resolve_async(token).await?;
    require_sync_key(&token)?;
    let root = crate::vaultscope::require_approved(&app, &root)?;
    let _run_guard = SyncRunGuard::acquire()?;
    let _access = crate::vaulttransaction::access(&root).await?;
    let started = Instant::now();
    let base = base.trim_end_matches('/').to_string();
    let pin = normalize_pin(pin)?;
    let retry_set: Option<std::collections::HashSet<String>> = retry
        .map(|rels| {
            rels.into_iter()
                .filter(|rel| !rel.trim().is_empty())
                .collect()
        })
        .filter(|rels: &std::collections::HashSet<String>| !rels.is_empty());

    // A cancel sent while this run waited for vault access stops it here.
    let result = if cancelled() {
        Err(cancelled_error())
    } else {
        run_sync(&app, root, base, token, pin, retry_set, peer_name, started).await
    };
    settle_sync_run(result, started, cancelled(), |level, message| {
        emit_log(&app, level, message);
        emit_progress(&app, "done", 0, 0, "");
        flush_sync_events(&app);
    })
}

/// Every early exit still sends the final progress frame and drains the
/// console. A run cancelled at any step returns a cancelled report, not an error.
fn settle_sync_run(
    result: Result<SyncReport, String>,
    started: Instant,
    was_cancelled: bool,
    end: impl FnOnce(&str, &str),
) -> Result<SyncReport, String> {
    match result {
        Ok(report) => Ok(report),
        Err(_) if was_cancelled => {
            end("info", "sync stopping — no incomplete work was committed");
            Ok(cancelled_report(started))
        }
        Err(error) => {
            end("error", &format!("sync stopped: {error}"));
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_sync(
    app: &tauri::AppHandle,
    root: PathBuf,
    base: String,
    token: String,
    pin: Option<String>,
    retry_set: Option<std::collections::HashSet<String>>,
    peer_name: Option<String>,
    started: Instant,
) -> Result<SyncReport, String> {
    let app = app.clone();

    emit_log(
        &app,
        "info",
        format!(
            "sync started — peer {base}, pin {}{}",
            pin.as_deref()
                .map(short_id)
                .unwrap_or("none (trust-on-first-use)"),
            retry_set
                .as_ref()
                .map(|rels| format!(", retrying {} failed files", rels.len()))
                .unwrap_or_default()
        ),
    );

    emit_progress(&app, "manifest", 0, 0, "");

    // 1. Remote manifest over pinned TLS. Establishes (and verifies, when a
    //    pin is known) the peer's certificate before any vault data moves.
    let peer = match connect_peer(&app, &root, &base, &token, pin.clone(), started).await? {
        ControlFlow::Continue(peer) => peer,
        ControlFlow::Break(report) => return Ok(report),
    };

    // 2. Local manifest — fresh streaming hashes off the async runtime. The
    //    served-change count is read first, so a server write during the scan
    //    also forces the rescan.
    let served_mark = served_vault_changes();
    let local = match scan_local_manifest(&app, &root, started).await? {
        ControlFlow::Continue(local) => local,
        ControlFlow::Break(report) => return Ok(report),
    };
    let (local, remote, mut failed) =
        exchange_journals(&app, &root, &base, &peer, (local, served_mark)).await?;

    // 3. Diff.
    let peer_base = load_peer_base(root.clone(), peer.fingerprint.clone()).await?;
    let diff = sync_core::diff_manifests_from_base(&local, &remote, &peer_base);
    emit_log(
        &app,
        "info",
        format!(
            "diff — pull {}, push {}, conflicts {}, up-to-date {}",
            diff.pull.len() + diff.pull_replace.len(),
            diff.push.len() + diff.push_replace.len(),
            diff.conflict.len(),
            diff.same
        ),
    );

    // 4. Pin every transfer to the established fingerprint. A mismatch aborts
    //    during the TLS handshake, before the body is sent.
    let PeerSession {
        client,
        token,
        fingerprint,
        own_fingerprint,
    } = peer;
    // `establish_sync_credential` returns a client pinned to the fingerprint
    // it verified, with or without a saved pin.
    let transfer_client = client;
    let plan = TransferPlan {
        root: &root,
        diff: &diff,
        local: &local,
        remote: &remote,
        peer_base: &peer_base,
        retry_set: retry_set.as_ref(),
        host: sync_core::conflict_source(
            peer_name.as_deref().unwrap_or(""),
            &sync_core::host_of_base(&base),
        ),
    };
    let jobs = plan_jobs(&app, plan, &mut failed).await?;

    // 5. Transfers — bounded concurrency over the one pooled client.
    let totals = run_transfers(
        &app,
        &transfer_client,
        &base,
        &token,
        &root,
        jobs,
        &mut failed,
    )
    .await;

    if failed.is_empty() && !totals.was_cancelled {
        let final_local = scan_final_local(&root).await?;
        let base_result = record_sync_base(
            final_local,
            &transfer_client,
            &base,
            &token,
            &own_fingerprint,
            &root,
            &fingerprint,
        )
        .await;
        if let Err(error) = base_result {
            failed.push(SyncFailureItem {
                rel: String::new(),
                op: "baseline".to_string(),
                error,
            });
        }
    }

    let report = SyncReport {
        fingerprint,
        pulled: totals.pulled,
        pushed: totals.pushed,
        conflicts: totals.conflicts,
        up_to_date: diff.same,
        failed,
        bytes_pulled: totals.bytes_pulled,
        bytes_pushed: totals.bytes_pushed,
        total_local: local.len() as u32,
        total_remote: remote.len() as u32,
        duration_ms: started.elapsed().as_millis() as u64,
        cancelled: totals.was_cancelled,
    };
    emit_progress(&app, "done", totals.done, totals.total, "");
    emit_log(
        &app,
        if report.failed.iter().any(|f| f.error != "cancelled") {
            "warn"
        } else {
            "info"
        },
        format!(
            "sync finished in {}ms — ↓{} (+{} conflict copies) ↑{}, {} up-to-date, {} failed{}",
            report.duration_ms,
            report.pulled,
            report.conflicts,
            report.pushed,
            report.up_to_date,
            report.failed.len(),
            if report.cancelled { ", cancelled" } else { "" }
        ),
    );
    // Drain the coalescer now so the "done" progress and this final line reach
    // the console immediately instead of waiting out the flush window.
    flush_sync_events(&app);
    Ok(report)
}

/// End a run that was cancelled between phases: nothing incomplete was committed.
fn finish_cancelled(app: &tauri::AppHandle, message: &str, started: Instant) -> SyncReport {
    emit_log(app, "info", message);
    let report = cancelled_report(started);
    emit_progress(app, "done", 0, 0, "");
    flush_sync_events(app);
    report
}

/// The peer as established in phase 1: a pinned client, the scoped credential,
/// and both sides' identities.
struct PeerSession {
    client: reqwest::Client,
    token: String,
    fingerprint: String,
    own_fingerprint: String,
}

/// Phase 1: establish the credential, fetch and check the peer's manifest and
/// journal, and bind the peer's journal device to its certificate.
async fn connect_peer(
    app: &tauri::AppHandle,
    root: &Path,
    base: &str,
    token: &str,
    pin: Option<String>,
    started: Instant,
) -> Result<ControlFlow<SyncReport, PeerSession>, String> {
    let (client, token, fingerprint) = establish_sync_credential(base, token, pin).await?;
    let manifest_started = Instant::now();
    let remote_manifest = match fetch_manifest_with(&client, base, &token).await {
        Ok(files) => files,
        Err(e) => {
            if cancelled() {
                return Ok(ControlFlow::Break(finish_cancelled(
                    app,
                    "sync stopping — no incomplete manifest work was committed",
                    started,
                )));
            }
            emit_log(app, "error", format!("remote manifest failed: {e}"));
            return Err(e);
        }
    };
    if remote_manifest.journal_version != sync_core::JOURNAL_VERSION {
        return Err(
            "Peer uses an unsupported journal protocol. Update Mesa before syncing.".to_string(),
        );
    }
    if remote_manifest.sync_protocol_version != sync_core::SYNC_PROTOCOL_VERSION {
        return Err(
            "Peer uses an unsupported sync protocol. Update Mesa before syncing.".to_string(),
        );
    }
    // `fetch_manifest_with` already refused any entry that fails `is_peer_rel`.
    let remote = remote_manifest.files;
    emit_log(
        app,
        "info",
        format!(
            "remote manifest — {} files, {} bytes total, fetched in {}ms (peer cert {})",
            remote.len(),
            remote.iter().map(|e| e.size).sum::<u64>(),
            manifest_started.elapsed().as_millis(),
            short_id(&fingerprint)
        ),
    );

    let remote_journal = fetch_journal_with(&client, base, &token).await?;
    bind_peer_journal(
        root.to_path_buf(),
        fingerprint.clone(),
        remote_journal.device.clone(),
    )
    .await?;
    let own_fingerprint = get_identity_async(app).await?.fingerprint.clone();
    Ok(ControlFlow::Continue(PeerSession {
        client,
        token,
        fingerprint,
        own_fingerprint,
    }))
}

/// Phase 2: a complete local manifest, or an error before any journal or file
/// planning when the scan skipped a path.
async fn scan_local_manifest(
    app: &tauri::AppHandle,
    root: &Path,
    started: Instant,
) -> Result<ControlFlow<SyncReport, Vec<ManifestEntry>>, String> {
    emit_progress(app, "scan", 0, 0, "");
    let scan_started = Instant::now();
    let scan_root = root.to_path_buf();
    let (local, skipped) = run_blocking(move || {
        let _scan_guard = manifest_lock().lock().map_err(|e| e.to_string())?;
        sync_core::build_manifest_cancellable(&scan_root, cancel_flag()).ok_or_else(cancelled_error)
    })
    .await?;
    if cancelled() {
        return Ok(ControlFlow::Break(finish_cancelled(
            app,
            "sync stopping — local scan result discarded",
            started,
        )));
    }
    for (rel, err) in &skipped {
        emit_log(app, "warn", format!("local scan skipped {rel}: {err}"));
    }
    if !skipped.is_empty() {
        emit_log(
            app,
            "warn",
            "local vault scan is incomplete; sync stopped before journal or file planning",
        );
        return Err("Local vault scan is incomplete. Fix the listed paths and retry; Mesa did not infer any deletes or renames.".to_string());
    }
    emit_log(
        app,
        "info",
        format!(
            "local manifest — {} files hashed in {}ms",
            local.len(),
            scan_started.elapsed().as_millis(),
        ),
    );
    Ok(ControlFlow::Continue(local))
}

/// True when applying the peer's journal ran any operation, whatever its
/// result.
fn peer_operations_ran(outcomes: &[sync_core::JournalOperationOutcome]) -> bool {
    !outcomes.is_empty()
}

/// Counts steps of this device's own sync server that may have changed vault
/// files: a peer journal that ran an operation, a committed received file.
static SERVED_VAULT_CHANGES: AtomicU64 = AtomicU64::new(0);

pub(super) fn note_served_vault_change() {
    SERVED_VAULT_CHANGES.fetch_add(1, Ordering::AcqRel);
}

fn served_vault_changes() -> u64 {
    SERVED_VAULT_CHANGES.load(Ordering::Acquire)
}

/// True when the vault may differ from the scan taken when the served-change
/// count was `mark`: the peer's journal ran an operation here, or this
/// device's server changed files since (`now`). Only then is a second full
/// scan (a hash of every file) needed.
fn rescan_needed(outcomes: &[sync_core::JournalOperationOutcome], mark: u64, now: u64) -> bool {
    peer_operations_ran(outcomes) || now != mark
}

/// Record local deletes/renames, deliver them, apply the peer's operations and
/// rescan when the vault may have changed since the first scan. Returns the fresh local and remote manifests and per-operation
/// failures.
async fn exchange_journals(
    app: &tauri::AppHandle,
    root: &Path,
    base: &str,
    peer: &PeerSession,
    (local, served_mark): (Vec<ManifestEntry>, u64),
) -> Result<(Vec<ManifestEntry>, Vec<ManifestEntry>, Vec<SyncFailureItem>), String> {
    let mut failed: Vec<SyncFailureItem> = Vec::new();
    // Record externally-made deletes/renames before applying the peer's intent.
    // The snapshot means a crash after an OS delete is reconstructed on the
    // next sync instead of silently resurrecting the file.
    let (local_journal, local) = run_blocking({
        let root = root.to_path_buf();
        move || {
            sync_core::reconcile_complete_journal(&root, &local, &[])
                .map(|reconciled| (reconciled, local))
                .map_err(|error| error.to_string())
        }
    })
    .await?;
    if let Some(warning) = &local_journal.warning {
        emit_log(app, "warn", warning.clone());
    }
    let local_journal = local_journal.journal;
    // Deliver local intent before calculating the ordinary file transfer plan.
    // The receiver applies a delete/rename and we then re-fetch its
    // manifest, so an initiator cannot pull the old path back in the same run.
    let remote_journal = deliver_journal_with(
        &peer.client,
        base,
        &peer.token,
        &local_journal,
        &peer.own_fingerprint,
    )
    .await
    .map_err(|error| format!("Peer rejected journal delivery: {error}"))?;
    let refreshed = fetch_manifest_with(&peer.client, base, &peer.token).await?;
    if refreshed.journal_version != sync_core::JOURNAL_VERSION
        || refreshed.sync_protocol_version != sync_core::SYNC_PROTOCOL_VERSION
    {
        return Err("Peer sync protocol changed during transfer".to_string());
    }
    let remote = refreshed.files;
    let (_local_journal, outcomes) = run_blocking({
        let root = root.to_path_buf();
        let remote_journal = remote_journal.clone();
        move || {
            sync_core::apply_incoming_journal(&root, &remote_journal)
                .map_err(|error| error.to_string())
        }
    })
    .await?;
    let vault_may_differ = rescan_needed(&outcomes, served_mark, served_vault_changes());
    for outcome in outcomes {
        let op = outcome.operation;
        match outcome.result {
            Ok(sync_core::JournalApply::Applied | sync_core::JournalApply::AlreadyApplied) => {
                emit_log(
                    app,
                    "info",
                    format!(
                        "applied peer {} {}",
                        match op.kind {
                            sync_core::JournalOperationKind::Delete => "delete",
                            sync_core::JournalOperationKind::Rename => "rename",
                            sync_core::JournalOperationKind::Restore => "restore",
                        },
                        op.from
                    ),
                );
            }
            Ok(sync_core::JournalApply::Conflict) => {
                failed.push(SyncFailureItem { rel: op.from.clone(), op: "journal".to_string(), error: "peer delete/rename conflicts with changed local content; local copy was preserved".to_string() });
                emit_log(
                    app,
                    "warn",
                    format!(
                        "preserved local content for conflicting peer operation {}",
                        op.from
                    ),
                );
            }
            Err(error) => failed.push(SyncFailureItem {
                rel: op.from.clone(),
                op: "journal".to_string(),
                error: error.to_string(),
            }),
        }
    }
    if !vault_may_differ {
        // The peer had no delete, rename or restore for this device and this
        // device's server changed no file since the scan: the manifest from
        // the first scan and the journal reconciled against it still stand.
        // Transfers check each file's bytes again when they run.
        return Ok((local, remote, failed));
    }
    // Remote operations changed the local filesystem. Rebuild from the
    // fresh bytes before the ordinary file diff.
    let scan_root = root.to_path_buf();
    let (local, rescanned_skipped) = run_blocking(move || {
        let _scan_guard = manifest_lock().lock().map_err(|error| error.to_string())?;
        sync_core::build_manifest_cancellable(&scan_root, cancel_flag()).ok_or_else(cancelled_error)
    })
    .await?;
    if !rescanned_skipped.is_empty() {
        emit_log(app, "warn", "local vault scan became incomplete after peer operations; ordinary transfer planning was stopped");
        return Err("Local vault scan is incomplete after peer operations. Fix the listed paths and retry; Mesa did not infer any deletes.".to_string());
    }
    let root_for_journal = root.to_path_buf();
    let local_for_journal = local.clone();
    let reconciled = run_blocking(move || {
        sync_core::reconcile_complete_journal(
            &root_for_journal,
            &local_for_journal,
            &rescanned_skipped,
        )
        .map_err(|error| error.to_string())
    })
    .await?;
    if let Some(warning) = reconciled.warning {
        emit_log(app, "warn", warning);
    }
    Ok((local, remote, failed))
}

/// Inputs for turning a diff into transfer jobs.
struct TransferPlan<'a> {
    root: &'a Path,
    diff: &'a sync_core::ManifestDiff,
    local: &'a [ManifestEntry],
    remote: &'a [ManifestEntry],
    peer_base: &'a [sync_core::JournalEntry],
    retry_set: Option<&'a std::collections::HashSet<String>>,
    host: String,
}

/// Phase 4: one job per pull, push, replace and new conflict copy. A conflict
/// whose identical copy already exists is skipped; a failed copy scan is
/// reported in `failed`.
async fn plan_jobs(
    app: &tauri::AppHandle,
    plan: TransferPlan<'_>,
    failed: &mut Vec<SyncFailureItem>,
) -> Result<Vec<Job>, String> {
    let TransferPlan {
        root,
        diff,
        local,
        remote,
        peer_base,
        retry_set,
        host,
    } = plan;
    let remote_by_rel: std::collections::HashMap<&str, &ManifestEntry> =
        remote.iter().map(|e| (e.rel.as_str(), e)).collect();
    let local_by_rel: std::collections::HashMap<&str, &ManifestEntry> =
        local.iter().map(|e| (e.rel.as_str(), e)).collect();
    let base_by_rel: std::collections::HashMap<&str, &sync_core::JournalEntry> = peer_base
        .iter()
        .map(|entry| (entry.rel.as_str(), entry))
        .collect();
    let date = sync_core::utc_date_string();
    let mut jobs: Vec<Job> = Vec::new();
    for rel in &diff.pull {
        if !retry_allows(retry_set, rel) {
            continue;
        }
        let e = remote_by_rel[rel.as_str()];
        jobs.push(Job {
            op: Op::Pull,
            rel: rel.clone(),
            dest_rel: rel.clone(),
            size: e.size,
            hash: e.hash.clone(),
            prior: None,
        });
    }
    for rel in &diff.pull_replace {
        if !retry_allows(retry_set, rel) {
            continue;
        }
        let e = remote_by_rel[rel.as_str()];
        let previous = base_by_rel[rel.as_str()];
        jobs.push(Job {
            op: Op::PullReplace,
            rel: rel.clone(),
            dest_rel: rel.clone(),
            size: e.size,
            hash: e.hash.clone(),
            prior: Some((previous.size, previous.hash.clone())),
        });
    }
    for rel in &diff.push {
        if !retry_allows(retry_set, rel) {
            continue;
        }
        let e = local_by_rel[rel.as_str()];
        jobs.push(Job {
            op: Op::Push,
            rel: rel.clone(),
            dest_rel: rel.clone(),
            size: e.size,
            hash: e.hash.clone(),
            prior: None,
        });
    }
    for rel in &diff.push_replace {
        if !retry_allows(retry_set, rel) {
            continue;
        }
        let e = local_by_rel[rel.as_str()];
        let previous = base_by_rel[rel.as_str()];
        jobs.push(Job {
            op: Op::PushReplace,
            rel: rel.clone(),
            dest_rel: rel.clone(),
            size: e.size,
            hash: e.hash.clone(),
            prior: Some((previous.size, previous.hash.clone())),
        });
    }
    // Conflicts: never overwrite local — pull the remote copy alongside it.
    // Skip when any contiguous numbered conflict copy is already identical.
    // A different same-day copy gets the next suffix during the verified
    // commit.
    // Existing copies are hashed in one blocking task, not on the runtime.
    let conflict_checks: Vec<(String, String, u64, String)> = diff
        .conflict
        .iter()
        .filter(|rel| retry_allows(retry_set, rel))
        .map(|rel| {
            let e = remote_by_rel[rel.as_str()];
            let dest_rel = sync_core::conflict_name(rel, &host, &date);
            (rel.clone(), dest_rel, e.size, e.hash.clone())
        })
        .collect();
    let conflict_present = {
        let root = root.to_path_buf();
        let checks: Vec<(String, u64, String)> = conflict_checks
            .iter()
            .map(|(_, dest_rel, size, hash)| (dest_rel.clone(), *size, hash.clone()))
            .collect();
        run_blocking(move || {
            Ok(checks
                .iter()
                .map(|(dest_rel, size, hash)| {
                    sync_core::conflict_copy_already_present(&root, dest_rel, *size, hash)
                })
                .collect::<Vec<_>>())
        })
        .await?
    };
    for ((rel, dest_rel, _, _), present) in conflict_checks.iter().zip(conflict_present) {
        let e = remote_by_rel[rel.as_str()];
        let dest_rel = dest_rel.clone();
        let already = match present {
            Ok(already) => already,
            Err(error) => {
                emit_log(
                    app,
                    "warn",
                    format!("conflict copy scan for {rel} failed: {error}"),
                );
                failed.push(SyncFailureItem {
                    rel: rel.clone(),
                    op: Op::Conflict.name().to_string(),
                    error: format!("conflict copy scan failed: {error}"),
                });
                continue;
            }
        };
        if already {
            emit_log(
                app,
                "info",
                format!("conflict copy for {rel} already current — skipped"),
            );
            continue;
        }
        jobs.push(Job {
            op: Op::Conflict,
            rel: rel.clone(),
            dest_rel,
            size: e.size,
            hash: e.hash.clone(),
            prior: None,
        });
    }
    Ok(jobs)
}

/// Counters from the transfer phase.
#[derive(Default)]
struct TransferTotals {
    total: usize,
    done: usize,
    pulled: u32,
    pushed: u32,
    conflicts: u32,
    bytes_pulled: u64,
    bytes_pushed: u64,
    was_cancelled: bool,
}

/// Phase 5: run every job over the one pooled client with bounded
/// concurrency. Failures and cancellations land in `failed`.
async fn run_transfers(
    app: &tauri::AppHandle,
    transfer_client: &reqwest::Client,
    base: &str,
    token: &str,
    root: &Path,
    jobs: Vec<Job>,
    failed: &mut Vec<SyncFailureItem>,
) -> TransferTotals {
    let mut totals = TransferTotals {
        total: jobs.len(),
        ..TransferTotals::default()
    };
    emit_progress(app, "transfer", 0, totals.total, "");

    // Admit only a small batch at a time. A semaphore limits active I/O but a
    // task-per-file queue still allocates one future and captures several
    // clones for every file in a large vault.
    let sem = Arc::new(tokio::sync::Semaphore::new(TRANSFER_CONCURRENCY));
    run_bounded(
        std::collections::VecDeque::from(jobs),
        TRANSFER_QUEUE_LIMIT,
        |job| {
            let client = transfer_client.clone();
            let base = base.to_string();
            let token = token.to_string();
            let root = root.to_path_buf();
            let sem = sem.clone();
            async move {
                let permit = tokio::select! {
                    _ = wait_for_cancel() => return JobOutcome { op: job.op, rel: job.rel, bytes: 0, result: Err(cancelled_error()) },
                    permit = sem.acquire_owned() => match permit {
                        Ok(permit) => permit,
                        Err(_) => return JobOutcome { op: job.op, rel: job.rel, bytes: 0, result: Err("transfer scheduler stopped".to_string()) },
                    },
                };
                if crate::sync::cancelled() {
                    return JobOutcome { op: job.op, rel: job.rel, bytes: 0, result: Err(cancelled_error()) };
                }
                let result = run_job(client, base, token, root, job).await;
                drop(permit);
                result
            }
        },
        |joined| {
            let outcome = match joined {
                Ok(o) => o,
                Err(e) => {
                    emit_log(app, "error", format!("transfer task panicked: {e}"));
                    return;
                }
            };
            totals.done += 1;
            emit_progress(app, "transfer", totals.done, totals.total, &outcome.rel);
            match outcome.result {
                Ok(success) => {
                    match outcome.op {
                        Op::Pull | Op::PullReplace => {
                            if success.changed {
                                totals.pulled += 1;
                            }
                            totals.bytes_pulled += outcome.bytes;
                        }
                        Op::Push | Op::PushReplace => {
                            totals.pushed += 1;
                            totals.bytes_pushed += outcome.bytes;
                        }
                        Op::Conflict => {
                            if success.changed {
                                totals.conflicts += 1;
                            }
                            totals.bytes_pulled += outcome.bytes;
                        }
                    }
                    emit_log(
                        app,
                        "info",
                        format!("{} {} — {}", outcome.op.name(), outcome.rel, success.detail),
                    );
                }
                Err(error) => {
                    if error == "cancelled" {
                        totals.was_cancelled = true;
                    } else {
                        emit_log(
                            app,
                            "error",
                            format!("{} {} failed: {error}", outcome.op.name(), outcome.rel),
                        );
                    }
                    failed.push(SyncFailureItem {
                        rel: outcome.rel,
                        op: outcome.op.name().to_string(),
                        error,
                    });
                }
            }
        },
    )
    .await;
    totals
}

/// Run `jobs` as tasks with at most `limit` admitted at a time, and admit the
/// next job as soon as one ends. A slow job holds one slot, never a batch.
async fn run_bounded<J, O, Fut>(
    mut jobs: std::collections::VecDeque<J>,
    limit: usize,
    mut start: impl FnMut(J) -> Fut,
    mut done: impl FnMut(Result<O, tokio::task::JoinError>),
) where
    O: Send + 'static,
    Fut: std::future::Future<Output = O> + Send + 'static,
{
    assert!(limit > 0, "a zero limit would drop every job");
    let mut set = tokio::task::JoinSet::new();
    loop {
        while set.len() < limit {
            let Some(job) = jobs.pop_front() else { break };
            set.spawn(start(job));
        }
        match set.join_next().await {
            Some(joined) => done(joined),
            None => break,
        }
    }
}

/// The post-transfer local manifest; an incomplete scan is the inner error.
async fn scan_final_local(root: &Path) -> Result<Result<Vec<ManifestEntry>, String>, String> {
    let final_root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let _scan_guard = manifest_lock().lock().map_err(|error| error.to_string())?;
        let (entries, skipped) = sync_core::build_manifest(&final_root);
        if !skipped.is_empty() {
            return Err("final local scan is incomplete".to_string());
        }
        Ok::<_, String>(entries)
    })
    .await
    .map_err(|error| error.to_string())
}

/// After a clean run, agree on the common baseline with the peer and store it.
async fn record_sync_base(
    final_local: Result<Vec<ManifestEntry>, String>,
    transfer_client: &reqwest::Client,
    base: &str,
    token: &str,
    own_fingerprint: &str,
    root: &Path,
    fingerprint: &str,
) -> Result<(), String> {
    let final_local = final_local?;
    let final_remote = fetch_manifest_with(transfer_client, base, token).await?;
    if final_remote.sync_protocol_version != sync_core::SYNC_PROTOCOL_VERSION
        || final_remote.journal_version != sync_core::JOURNAL_VERSION
    {
        return Err("peer sync protocol changed during transfer".to_string());
    }
    let common = sync_core::common_baseline(&final_local, &final_remote.files);
    let response = transfer_client
        .put(format!("{}/sync/base", base.trim_end_matches('/')))
        .bearer_auth(token)
        .header("x-mesa-fingerprint", own_fingerprint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&common).map_err(|error| error.to_string())?)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(friendly_err)?;
    if !response.status().is_success() {
        return Err(format!(
            "peer did not accept sync base: {}",
            response.status()
        ));
    }
    store_peer_base(root.to_path_buf(), fingerprint.to_string(), common).await?;
    Ok(())
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
