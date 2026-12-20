//! Per-session HTTP completion callbacks for external work-queue dispatchers.
//!
//! A session created with `callback_url` set receives a fire-and-forget HTTP
//! POST when it transitions into Idle, Waiting, or Error, so a headless
//! dispatcher can react to completion without polling `GET /api/sessions`.
//! Subscribes to the same `state.status_tx` broadcast the web-push consumer
//! (`push.rs`) uses, but applies a short debounce instead of push's
//! dwell+cooldown: a legitimate second Idle a minute later is real signal a
//! dispatcher needs, not noise to suppress, so only sub-second tmux-scrape
//! flicker gets collapsed. The debounce mirrors `status_hooks.rs`'s
//! generation-counter pattern (the TUI's own status-command hooks), ported
//! to async. See #3156.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;

use super::push::StatusChange;
use super::AppState;
use crate::public_network::{
    build_pinned_client, is_forbidden_target, resolve_vetted_addrs, strip_ipv6_brackets,
};
use crate::session::Status;

/// Debounce window before firing: absorbs sub-second tmux-scrape flicker
/// (Waiting -> Running -> Waiting) without push's 60s cooldown, since a real
/// second Idle a minute later is signal a dispatcher needs, not noise.
const DEBOUNCE_MS: u64 = 500;

/// Bounded concurrency for outbound callback POSTs, mirrors `push.rs`'s
/// `SEND_CONCURRENCY` so a session with a slow/dead callback endpoint can't
/// let outstanding requests grow unbounded.
const DISPATCH_CONCURRENCY: usize = 8;

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize)]
struct CallbackPayload {
    session_id: String,
    old_status: &'static str,
    new_status: &'static str,
    at: String,
    /// Per-process monotonic counter (resets on daemon restart) so a
    /// dispatcher can discard an out-of-order delivery caused by network
    /// jitter between two async POSTs.
    seq: u64,
}

#[derive(Debug, Clone, Copy)]
struct DebounceEntry {
    generation: u64,
}

fn debounce_state() -> &'static Mutex<HashMap<String, DebounceEntry>> {
    static STATE: OnceLock<Mutex<HashMap<String, DebounceEntry>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register a transition for `session_id` and return its generation. The
/// newest generation is the one allowed to fire, so a burst within the
/// debounce window collapses to its last member.
fn bump_debounce(session_id: &str) -> u64 {
    let mut guard = debounce_state().lock().unwrap();
    let entry = guard
        .entry(session_id.to_string())
        .or_insert(DebounceEntry { generation: 0 });
    entry.generation = entry.generation.wrapping_add(1);
    entry.generation
}

/// Whether the waking debounce task still owns firing for `session_id`, and
/// if so drop its entry: the map only needs to hold sessions with a debounce
/// window in flight, otherwise it would retain one entry per session id for
/// the daemon's lifetime.
///
/// Check and removal share one lock acquisition on purpose. Releasing between
/// them would let a transition arriving in that gap insert a fresh entry that
/// this call then deletes, stranding that newer task with nothing to claim.
/// A superseded task removes nothing: the newer generation's task owns the
/// entry and will clean it up when it fires.
fn claim_debounce(session_id: &str, generation: u64) -> bool {
    let mut guard = debounce_state().lock().unwrap();
    match guard.get(session_id) {
        Some(entry) if entry.generation == generation => {
            guard.remove(session_id);
            true
        }
        _ => false,
    }
}

/// Create-time validation.
pub fn validate_callback_url(raw: &str) -> Result<(), String> {
    let url =
        reqwest::Url::parse(raw).map_err(|e| format!("callback_url is not a valid URL: {e}"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("callback_url must be http or https".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "callback_url has no host".to_string())?;
    if let Ok(ip) = strip_ipv6_brackets(host).parse::<IpAddr>() {
        if is_forbidden_target(ip) {
            return Err(
                "callback_url resolves to a loopback/private/link-local address".to_string(),
            );
        }
    }
    Ok(())
}

fn is_fire_worthy(status: Status) -> bool {
    matches!(status, Status::Idle | Status::Waiting | Status::Error)
}

fn fires_for(change: &StatusChange) -> bool {
    !change.rearms_error() && !change.boot_seed && is_fire_worthy(change.new)
}

/// `status` of `inst` as Clients read it, when that is one a callback reports.
fn fire_worthy_shown(inst: &crate::session::Instance, status: Status) -> Option<Status> {
    Some(inst.shown_status_of(status)).filter(|shown| is_fire_worthy(*shown))
}

/// Dispatch debounced callbacks for fire-worthy status transitions.
pub async fn spawn_consumer(state: Arc<AppState>) {
    let work = state.runtime.work.clone();
    work.spawn("server.callback_consumer", async move {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(DISPATCH_CONCURRENCY));
        let mut rx = state.status_tx.subscribe();
        loop {
            tokio::select! {
                biased;
                _ = state.shutdown.cancelled() => return,
                recv = rx.recv() => {
                    match recv {
                        Ok(change) => {
                            handle_status_change(state.clone(), semaphore.clone(), change).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!(target: "http.middleware", lagged = n, "callback: consumer lagged, skipped events");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            tracing::info!(target: "http.middleware", "callback: status channel closed, consumer exiting");
                            return;
                        }
                    }
                }
            }
        }
    });
}

async fn handle_status_change(
    state: Arc<AppState>,
    semaphore: Arc<tokio::sync::Semaphore>,
    change: StatusChange,
) {
    if !fires_for(&change) {
        return;
    }
    // A live pane without detection reads as Running to Clients, so its raw Idle fires nothing.
    let old_status = {
        let instances = state.instances.read().await;
        match instances.iter().find(|i| i.id == change.instance_id) {
            Some(inst) if fire_worthy_shown(inst, change.new).is_some() => {
                inst.shown_status_of(change.old)
            }
            _ => return,
        }
    };
    let session_id = change.instance_id.clone();
    let generation = bump_debounce(&session_id);

    let work = state.runtime.work.clone();
    work.spawn("server.callback_send", async move {
        tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(DEBOUNCE_MS)) => {}
        }
        // Superseded by a later transition within the debounce window? That
        // later transition owns firing (or dropping).
        if !claim_debounce(&session_id, generation) {
            return;
        }

        let (callback_url, current_status) = {
            let instances = state.instances.read().await;
            match instances.iter().find(|i| i.id == session_id) {
                Some(inst) => (
                    inst.callback_url.clone(),
                    fire_worthy_shown(inst, inst.status),
                ),
                None => return,
            }
        };
        let Some(callback_url) = callback_url else {
            return;
        };
        // Re-check the CURRENT status (not the event's `new`).
        let Some(current_status) = current_status else {
            return;
        };

        let Ok(url) = reqwest::Url::parse(&callback_url) else {
            return;
        };
        let Ok(_permit) = semaphore.acquire_owned().await else {
            return;
        };
        let Some(vetted) = resolve_vetted_addrs(&url).await else {
            tracing::warn!(
                target: "http.middleware",
                session_id = %session_id,
                "callback: target resolved to a forbidden address, skipping dispatch"
            );
            return;
        };
        // Pin the vetted addresses so the connect cannot re-resolve to a
        // different host than the one just approved (DNS rebinding).
        let Some(host) = url.host_str().map(strip_ipv6_brackets) else {
            return;
        };
        let client = match build_pinned_client(host, &vetted) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    target: "http.middleware",
                    session_id = %session_id,
                    error = %e,
                    "callback: failed to build pinned client"
                );
                return;
            }
        };

        let payload = CallbackPayload {
            session_id: session_id.clone(),
            // PascalCase, matching the REST `status` field the same dispatcher
            // reads from `GET /api/sessions`; `as_str()` is the lowercase
            // CLI/hook vocabulary and would not compare equal. See #3187.
            old_status: old_status.wire_str(),
            new_status: current_status.wire_str(),
            at: change.at.to_rfc3339(),
            seq: NEXT_SEQ.fetch_add(1, Ordering::Relaxed),
        };
        if let Err(e) = client.post(url).json(&payload).send().await {
            tracing::warn!(
                target: "http.middleware",
                session_id = %session_id,
                error = %e,
                "callback: delivery failed"
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_for_live_moves_only() {
        let change = |old, new, boot_seed| StatusChange {
            instance_id: "sess-cb".into(),
            instance_title: "cb".into(),
            effective_profile: "default".into(),
            old,
            new,
            at: crate::time::Timestamp::now(),
            restores_prior: false,
            boot_seed,
        };
        // (old, new, boot seed, fires)
        for (old, new, boot_seed, want) in [
            (Status::Running, Status::Idle, false, true),
            (Status::Running, Status::Running, false, false),
            (Status::Error, Status::Error, false, false),
            (Status::Running, Status::Idle, true, false),
            (Status::Stopped, Status::Waiting, true, false),
        ] {
            assert_eq!(
                fires_for(&change(old, new, boot_seed)),
                want,
                "{old:?} {new:?} {boot_seed}"
            );
        }
    }

    #[test]
    fn validate_callback_url_rejects_unsafe_and_accepts_public_targets() {
        let cases = [
            "ftp://example.com/hook",                  // non-http scheme
            "http://127.0.0.1/hook",                   // v4 loopback
            "http://[::1]/hook",                       // v6 loopback
            "http://169.254.169.254/latest/meta-data", // cloud metadata (IMDS)
            "http://10.0.0.5/hook",                    // private
            "http://192.168.1.1/hook",                 // private
            "http://0.0.0.0/hook",                     // unspecified
            "http://198.51.100.1/hook",
            "http://203.0.113.1/hook",
            "http://192.88.99.1/hook",
            "http://[2001:db8::1]/hook",
            "http://[3fff::1]/hook",
            "http://[::ffff:203.0.113.1]/hook",
            // IPv4-mapped IPv6 forms.
            "http://[::ffff:127.0.0.1]/hook",
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://[::ffff:10.0.0.5]/hook",
            "http://[::ffff:192.168.1.1]/hook",
            // Other v6 forms carrying an embedded v4 that also has to be judged by the IPv4
            // rules, or the metadata service stays reachable through them.
            "http://[64:ff9b::169.254.169.254]/latest/meta-data", // NAT64
            "http://[64:ff9b::127.0.0.1]/hook",                   // NAT64 loopback
            "http://[::169.254.169.254]/latest/meta-data",        // IPv4-compatible
            "http://[::10.0.0.5]/hook",                           // IPv4-compatible private
            // Carrier-grade NAT (RFC 6598): routable to other tenants.
            "http://100.64.0.1/hook",
            "http://100.127.255.254/hook",
        ];
        for url in cases {
            assert!(validate_callback_url(url).is_err(), "must reject {url:?}");
        }

        let cases = [
            "https://dispatcher.example.com/hook",
            "http://1.1.1.1/hook",
            // A mapped *public* address stays allowed.
            "http://[::ffff:1.1.1.1]/hook",
            // 100.64.0.0/10 is CGNAT, but 100.63/100.128 are ordinary public space.
            "http://100.63.255.255/hook",
            "http://100.128.0.1/hook",
            // A genuine global v6 address is untouched by the embedded-v4 paths.
            "http://[2606:4700:4700::1111]/hook",
        ];
        for url in cases {
            assert!(validate_callback_url(url).is_ok(), "must accept {url:?}");
        }
    }

    /// A hostname resolving to loopback is refused; a public address yields
    /// addresses to pin, and pinning them builds a usable client.
    #[tokio::test]
    async fn vetted_addrs_refuse_localhost_and_pin_public_targets() {
        let localhost = reqwest::Url::parse("http://localhost/hook").unwrap();
        assert!(resolve_vetted_addrs(&localhost).await.is_none());

        let url = reqwest::Url::parse("http://1.1.1.1:8080/hook").unwrap();
        let addrs = resolve_vetted_addrs(&url)
            .await
            .expect("a public literal address must vet clean");
        assert!(!addrs.is_empty());
        let host = strip_ipv6_brackets(url.host_str().unwrap());
        assert!(build_pinned_client(host, &addrs).is_ok());
    }

    /// A callback reports the status GET and MCP show, so a live pane without detection
    /// that polls as Idle does not tell a dispatcher it finished.
    #[test]
    fn a_callback_fires_on_the_status_clients_read() {
        let cases = [
            ("my-shell", Status::Idle, None),
            ("my-shell", Status::Unknown, None),
            ("my-shell", Status::Error, Some(Status::Error)),
            ("claude", Status::Idle, Some(Status::Idle)),
            ("claude", Status::Running, None),
        ];
        for (tool, status, want) in cases {
            let mut inst = crate::session::Instance::new("s", "/tmp");
            inst.source_profile = "callback-shown-status-test".into();
            inst.tool = tool.into();
            assert_eq!(fire_worthy_shown(&inst, status), want, "{tool} {status:?}");
        }
    }

    fn debounce_contains(session_id: &str) -> bool {
        debounce_state().lock().unwrap().contains_key(session_id)
    }

    /// A flicker inside the debounce window collapses to its last transition:
    /// the superseded task must not fire, the newest one must, and the entry
    /// must not outlive the window (it used to be inserted and never removed
    /// outside tests, growing one entry per session id forever).
    #[test]
    fn debounce_collapses_flicker_and_leaves_no_entry() {
        let session_id = "cb-debounce-flicker";
        debounce_state().lock().unwrap().remove(session_id);

        let gen1 = bump_debounce(session_id);
        // A later transition (Waiting -> Running -> Waiting) arrives before
        // the first window elapses.
        let gen2 = bump_debounce(session_id);
        assert_ne!(gen1, gen2);

        // The superseded task loses and must leave the entry for the winner.
        assert!(
            !claim_debounce(session_id, gen1),
            "stale generation must not fire"
        );
        assert!(
            debounce_contains(session_id),
            "a losing task must not strand the winner by removing its entry"
        );

        // The newest task fires exactly once and cleans up after itself.
        assert!(
            claim_debounce(session_id, gen2),
            "newest generation must fire"
        );
        assert!(
            !debounce_contains(session_id),
            "the fired entry must be dropped, or the map grows for the daemon's lifetime"
        );
        assert!(
            !claim_debounce(session_id, gen2),
            "a fired generation must not be claimable twice"
        );
    }
}
