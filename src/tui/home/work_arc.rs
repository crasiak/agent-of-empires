use super::*;
use crate::session::work_arc::{self as arc, ArcState, ArcStatus, SourceError};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(super) struct ArcRefresh {
    pub(super) task: Option<tokio::task::JoinHandle<()>>,
    invalidated: tokio_util::sync::CancellationToken,
    target: Option<Instance>,
    updates: mpsc::Receiver<ArcUpdate>,
    sender: mpsc::Sender<ArcUpdate>,
    pub(super) checked: Option<(String, Instant)>,
    pub consent: Option<Instance>,
    steno_checked: Option<(String, Instant)>,
    /// When the background-row sweep last ran, and the row index it resumes from.
    steno_swept: Option<Instant>,
    steno_cursor: usize,
    /// The stenographer's live directory; `None` when there is no home directory.
    pub(super) steno_root: Option<std::path::PathBuf>,
}

/// Rows whose current conversation was never looked up (new rows, changed conversation ids)
/// that a tick looks up before anything else.
pub(super) const STENO_PENDING_PER_TICK: usize = 16;
/// Rows looked up synchronously after a snapshot is applied, before the next draw. The pass
/// lists the live root and its profiles' harness folders once, then per row stats the arc in
/// each profile holding its id and makes two capped reads of regular files (`arc.json` and
/// `state.json`, at most 64 KiB each, about 2 KiB in practice). Rows past the cap load on the
/// following ticks. Measured cost: see `steno::tests::prime_pass_timing` and the PR.
pub(super) const STENO_PRIME_CAP: usize = 256;

struct ArcUpdate {
    before: Instance,
    state: Option<Box<ArcState>>,
    status: ArcStatus,
}

impl Default for ArcRefresh {
    fn default() -> Self {
        let (sender, updates) = mpsc::channel();
        Self {
            task: None,
            invalidated: tokio_util::sync::CancellationToken::new(),
            target: None,
            updates,
            sender,
            checked: None,
            consent: None,
            steno_checked: None,
            steno_swept: None,
            steno_cursor: 0,
            steno_root: arc::steno::live_root(),
        }
    }
}

impl Drop for ArcRefresh {
    fn drop(&mut self) {
        self.invalidated.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn consent_unchanged(row: &Instance, before: &Instance) -> bool {
    row.work_arc_enabled
        && row.work_arc.consent_version == arc::CONSENT_VERSION
        && row.work_arc.consent_version == before.work_arc.consent_version
        && row.work_arc.epoch == before.work_arc.epoch
        && row.agent_session_id == before.agent_session_id
}

fn unchanged(row: &Instance, before: &Instance) -> bool {
    consent_unchanged(row, before)
        && row.agent_session_binding == before.agent_session_binding
        && row.active_execution == before.active_execution
        && row.lifecycle_generation == before.lifecycle_generation
}

fn source_status(error: SourceError) -> ArcStatus {
    match error {
        SourceError::Disabled => ArcStatus::Off,
        SourceError::Missing => ArcStatus::Missing,
        SourceError::Unavailable => ArcStatus::Unavailable,
        SourceError::Stale => ArcStatus::Stale,
        SourceError::Failed => ArcStatus::Failed,
    }
}

fn arc_storages(before: &Instance) -> Result<Vec<Storage>, SourceError> {
    let profiles = crate::session::list_profiles().map_err(|_| SourceError::Unavailable)?;
    let storages = profiles
        .into_iter()
        .map(|profile| {
            Storage::open(&profile, crate::file_watch::FileWatchService::noop())
                .map_err(|_| SourceError::Unavailable)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !storages
        .iter()
        .any(|store| store.profile() == before.source_profile)
    {
        return Err(SourceError::Unavailable);
    }
    Ok(storages)
}

fn unique_owner_in(
    before: &Instance,
    storages: &[Storage],
    cancel: &tokio_util::sync::CancellationToken,
) -> bool {
    let mut occurrences = 0;
    for storage in storages {
        let Ok(rows) = storage.load_work_arc_owners(before, cancel) else {
            return false;
        };
        for row in rows {
            if cancel.is_cancelled() {
                return false;
            }
            if row.id == before.id && storage.profile() == before.source_profile {
                occurrences += 1;
            } else if row.id == before.id
                || (row.agent_session_id.is_some()
                    && row.agent_session_id == before.agent_session_id)
            {
                return false;
            }
        }
    }
    occurrences == 1
}

fn locked_arc<R>(
    before: &Instance,
    cancel: &tokio_util::sync::CancellationToken,
    f: impl FnOnce(&Storage) -> Result<R, SourceError>,
) -> Result<R, SourceError> {
    if cancel.is_cancelled() {
        return Err(SourceError::Unavailable);
    }
    let storages = arc_storages(before)?;
    crate::session::with_storages_locked_cancellable(&storages, cancel, || {
        if !unique_owner_in(before, &storages, cancel) {
            return Err(SourceError::Unavailable);
        }
        let storage = storages
            .iter()
            .find(|store| store.profile() == before.source_profile)
            .ok_or(SourceError::Unavailable)?;
        f(storage)
    })
    .map_err(|_| SourceError::Unavailable)?
}

struct ArcReceipt {
    before: Instance,
    identity: arc::ArcIdentity,
    nonce: String,
    result: Result<arc::GeneratedArc, arc::ArcFailure>,
}

async fn request_refresh(
    mut before: Instance,
    sender: &mpsc::Sender<ArcUpdate>,
    invalidated: &tokio_util::sync::CancellationToken,
) -> Option<ArcReceipt> {
    let snapshot = before.clone();
    let prepared = arc::bounded_source_cancellable(
        move |cancel| {
            locked_arc(&snapshot, &cancel, |storage| {
                let row = storage
                    .load_work_arc_owners(&snapshot, &cancel)
                    .map_err(|_| SourceError::Unavailable)?
                    .into_iter()
                    .find(|row| row.id == snapshot.id && unchanged(row, &snapshot))
                    .ok_or(SourceError::Disabled)?;
                arc::read_arc_source_cancellable(&row, &cancel)
            })
        },
        Duration::from_secs(2),
        invalidated,
    )
    .await;
    let bound = match prepared {
        Ok(value) => value,
        Err(error) => {
            let _ = sender.send(ArcUpdate {
                before,
                state: None,
                status: source_status(error),
            });
            return None;
        }
    };
    if arc::check_arc_route_cancellable(&bound, invalidated)
        .await
        .is_err()
    {
        let _ = sender.send(ArcUpdate {
            before,
            state: None,
            status: ArcStatus::Unavailable,
        });
        return None;
    }
    let identity = bound.identity();
    let reserved_identity = identity.clone();
    let snapshot = before.clone();
    let reserved = arc::bounded_source_cancellable(
        move |cancel| {
            locked_arc(&snapshot, &cancel, |storage| {
                storage
                    .update_changed_cancellable_under_lock(&cancel, |rows, _| {
                        let Some(row) = rows
                            .iter_mut()
                            .find(|row| row.id == snapshot.id && unchanged(row, &snapshot))
                        else {
                            return Ok((None, false));
                        };
                        if !arc::read_arc_source_cancellable(row, &cancel)
                            .is_ok_and(|latest| latest.identity() == reserved_identity)
                        {
                            return Ok((None, false));
                        }
                        let original = row.work_arc.clone();
                        let nonce = row.work_arc.reserve(&reserved_identity, chrono::Utc::now());
                        let changed = row.work_arc != original;
                        Ok((Some((nonce, row.work_arc.clone())), changed))
                    })
                    .map_err(|_| SourceError::Failed)
            })
        },
        Duration::from_secs(2),
        invalidated,
    )
    .await;
    let (nonce, state) = match reserved {
        Ok(Some((Some(nonce), state))) => (nonce, state),
        Ok(Some((None, state))) => {
            let status = if state
                .record
                .as_ref()
                .is_some_and(|r| r.identity == identity)
            {
                ArcStatus::Current
            } else if state.unavailable {
                ArcStatus::Unavailable
            } else if state.failed {
                ArcStatus::Failed
            } else if state.record.is_some() {
                ArcStatus::Stale
            } else {
                ArcStatus::Missing
            };
            let _ = sender.send(ArcUpdate {
                before,
                state: Some(state),
                status,
            });
            return None;
        }
        _ => {
            let _ = sender.send(ArcUpdate {
                before,
                state: None,
                status: ArcStatus::Unavailable,
            });
            return None;
        }
    };
    let _ = sender.send(ArcUpdate {
        before: before.clone(),
        state: Some(state.clone()),
        status: ArcStatus::Loading,
    });
    // Receipt projection is relative to this reservation, not a newer canonical reload.
    before.work_arc = state;
    #[cfg(test)]
    send_hook(&before).await;
    let snapshot = before.clone();
    let send_nonce = nonce.clone();
    let result = arc::request_arc_guarded(
        bound,
        Box::new(move |bound, stream, request, cancel| {
            locked_arc(&snapshot, cancel, |storage| {
                let row = storage
                    .load_work_arc_owners(&snapshot, cancel)
                    .map_err(|_| SourceError::Unavailable)?
                    .into_iter()
                    .find(|row| row.id == snapshot.id && unchanged(row, &snapshot))
                    .ok_or(SourceError::Disabled)?;
                if !row.work_arc.is_pending(&send_nonce) {
                    return Err(SourceError::Stale);
                }
                let latest = arc::read_arc_source_cancellable(&row, cancel)?;
                if &latest != bound {
                    return Err(SourceError::Stale);
                }
                bound.write_request(stream, request, cancel)
            })
        }),
        invalidated,
    )
    .await;
    Some(ArcReceipt {
        before,
        identity,
        nonce,
        result,
    })
}

async fn refresh(
    before: Instance,
    sender: mpsc::Sender<ArcUpdate>,
    invalidated: tokio_util::sync::CancellationToken,
) {
    let received = tokio::select! {
        biased;
        _ = invalidated.cancelled() => return,
        received = request_refresh(before, &sender, &invalidated) => received,
    };
    let Some(ArcReceipt {
        before,
        identity,
        nonce,
        result,
    }) = received
    else {
        return;
    };
    // UI invalidation stops source work and IPC, not bounded receipt accounting.
    let source_cancel = invalidated.child_token();
    let _source_guard = source_cancel.clone().drop_guard();
    let snapshot = before.clone();
    let finished = arc::bounded_source(
        move |cancel| {
            locked_arc(&snapshot, &cancel, |storage| {
                storage
                    .update_changed_cancellable_under_lock(&cancel, |rows, _| {
                        let Some(row) = rows
                            .iter_mut()
                            .find(|row| row.id == snapshot.id && consent_unchanged(row, &snapshot))
                        else {
                            return Ok((None, false));
                        };
                        if !row.work_arc.is_pending(&nonce) {
                            return Ok((None, false));
                        }
                        let fresh = !invalidated.is_cancelled()
                            && unchanged(row, &snapshot)
                            && row.work_arc.revision == snapshot.work_arc.revision
                            && identity.matches(row);
                        let route_refused =
                            result.as_ref().is_err_and(|failure| failure.route_refused);
                        let (status, record, usage) = match result {
                            Ok(generated) if !fresh => (ArcStatus::Stale, None, generated.usage),
                            Ok(generated) => {
                                match arc::read_arc_source_cancellable(row, &source_cancel) {
                                    Ok(latest)
                                        if !invalidated.is_cancelled()
                                            && latest.identity() == identity =>
                                    {
                                        (
                                            ArcStatus::Current,
                                            Some(arc::StoredArc {
                                                identity: generated.bound.identity(),
                                                at: chrono::Utc::now(),
                                                arc: generated.arc,
                                                selected_route: generated.selected_route,
                                                provider: generated.provider,
                                                model: generated.model,
                                                usage: generated.usage.clone(),
                                            }),
                                            generated.usage,
                                        )
                                    }
                                    Ok(_) => (ArcStatus::Stale, None, generated.usage),
                                    Err(error) => (source_status(error), None, generated.usage),
                                }
                            }
                            Err(failure) if !fresh => (ArcStatus::Stale, None, failure.usage),
                            Err(failure) => (source_status(failure.error), None, failure.usage),
                        };
                        if !row.work_arc.finish(&nonce, record, usage) {
                            return Ok((None, false));
                        }
                        if status == ArcStatus::Unavailable {
                            if route_refused && row.work_arc.last_attempt_usage.is_none() {
                                row.work_arc.cost = arc::ArcCost::NoRequest;
                            }
                            row.work_arc.unavailable = true;
                        }
                        Ok((Some((row.work_arc.clone(), status)), true))
                    })
                    .map_err(|_| SourceError::Failed)
            })
        },
        Duration::from_secs(2),
    )
    .await;
    let (state, status) = match finished {
        Ok(Some((state, status))) => (Some(state), status),
        Err(error) => (None, source_status(error)),
        _ => (None, ArcStatus::Failed),
    };
    let _ = sender.send(ArcUpdate {
        before,
        state,
        status,
    });
}

#[cfg(test)]
type SendHook = (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);
#[cfg(test)]
pub(super) static SEND_HOOK: std::sync::Mutex<Option<SendHook>> = std::sync::Mutex::new(None);
#[cfg(test)]
async fn send_hook(row: &Instance) {
    let hook = {
        let mut slot = SEND_HOOK.lock().unwrap();
        if slot.as_ref().is_some_and(|(id, _, _)| id == &row.id) {
            slot.take()
        } else {
            None
        }
    };
    if let Some((_, ready, release)) = hook {
        ready.send(()).unwrap();
        release.await.unwrap();
    }
}

impl HomeView {
    pub(super) fn invalidate_work_arc_selection(&mut self) {
        self.work_arc_refresh.invalidated.cancel();
        self.work_arc_refresh.target = None;
        self.work_arc_refresh.checked = None;
        for row in self.instances.values_mut() {
            if matches!(
                row.work_arc_status,
                Some(ArcStatus::Current | ArcStatus::Loading)
            ) {
                row.work_arc_status = None;
            }
        }
    }

    pub(super) fn toggle_work_arc(&mut self) {
        if let Some(id) = self.selected_session.clone() {
            self.toggle_work_arc_for(&id);
        }
    }

    pub(super) fn toggle_work_arc_for(&mut self, id: &str) {
        let Some(before) = self.get_instance(id).cloned() else {
            return;
        };
        if !arc::supported(&before) && !arc::steno::readable(&before) {
            return;
        }
        if before.work_arc_enabled {
            self.invalidate_work_arc_selection();
            if let Err(error) = self.apply_user_action(&before.id, |row| {
                row.work_arc_enabled = false;
                row.work_arc.invalidate();
                row.work_arc_status = None;
            }) {
                self.info_dialog = Some(InfoDialog::new(
                    "Work arc",
                    &format!("Could not pause: {error}"),
                ));
            }
        } else if !arc::supported(&before) {
            // Only the legacy Pi generator has anything to consent to. A Steno arc is shown
            // without the switch, so for any other session this never writes the flag.
        } else {
            self.work_arc_refresh.consent = Some(before);
            self.confirm_dialog = Some(ConfirmDialog::new(
                "Enable work arc for this Session?",
                "For this AoE Session, including successor Pi conversations, AoE will read bounded current user/assistant text and send it through the guarded Pi process's selected model route. Provider charges may apply; a virtual route may use another physical model. Local documents/history retain derived fields, provenance and spend limits. No prior arc values, raw history or field timestamps are sent; no remote upload. Refresh runs while the TUI is open, at most 1 attempt/5 minutes and 20/day per Session. Pause retains documents/history/budgets. Carried-forward text is not fresh evidence. Enable this Session?",
                "enable_work_arc",
            ).neutral().buttons("Enable", "Cancel"));
        }
    }

    pub(super) fn confirm_work_arc(&mut self) {
        let Some(before) = self.work_arc_refresh.consent.take() else {
            return;
        };
        if !self.get_instance(&before.id).is_some_and(|row| {
            row.agent_session_id == before.agent_session_id
                && row.active_execution == before.active_execution
                && row.work_arc.epoch == before.work_arc.epoch
                && arc::supported(row)
        }) {
            return;
        }
        if let Err(error) = self.apply_user_action(&before.id, |row| {
            row.work_arc_enabled = true;
            row.work_arc.consent_version = arc::CONSENT_VERSION;
            row.work_arc.invalidate();
            row.work_arc.cleared = false;
            row.work_arc_status = None;
        }) {
            self.info_dialog = Some(InfoDialog::new(
                "Work arc",
                &format!("Could not enable: {error}"),
            ));
        }
        if let Some(disk) = self
            .storages
            .get(&before.source_profile)
            .and_then(|storage| storage.load().ok())
            .and_then(|rows| rows.into_iter().find(|row| row.id == before.id))
        {
            if let Some(row) = self.instances.get_mut(&before.id) {
                row.work_arc_enabled = disk.work_arc_enabled;
                row.work_arc = disk.work_arc;
            }
        }
        self.work_arc_refresh.checked = None;
    }

    /// The cited windows of the selected session's record, as the stenographer wrote them.
    pub(super) fn open_steno_windows(&mut self, windows: &[u32]) {
        let Some((row, key, steno)) = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id))
            .and_then(|row| Some((row, arc::steno::ArcKey::of(row)?, arc::steno::arc(row)?)))
        else {
            return;
        };
        let names: Vec<_> = windows.iter().map(|w| format!("w{w}")).collect();
        let text = format!(
            "{}\n\nPress t for the transcript of these turns.",
            steno.windows_text(windows)
        );
        self.steno_windows = Some(StenoWindows {
            row: row.id.clone(),
            key,
            arc: steno.clone(),
            windows: windows.to_vec(),
        });
        self.info_dialog = Some(
            InfoDialog::new(
                &format!(
                    "Window {} (Up/Down to scroll, t: transcript)",
                    names.join(", ")
                ),
                &text,
            )
            .with_size(90, 30)
            .scrollable(),
        );
    }

    /// The record's events for the windows' turns, replacing their popup. Only while the row
    /// is still in the conversation the popup was opened for: after a `/clear`, a successor or
    /// a restart onto another conversation id, the old record is not opened under it.
    pub(super) fn open_steno_transcript(&mut self, popup: StenoWindows) {
        let StenoWindows {
            row,
            key,
            arc: steno,
            windows,
        } = popup;
        if self
            .get_instance(&row)
            .and_then(arc::steno::ArcKey::of)
            .as_ref()
            != Some(&key)
        {
            self.info_dialog = Some(InfoDialog::new(
                "Work arc",
                "The session has moved to another conversation since this window was opened; its record is not shown.",
            ));
            return;
        }
        let names: Vec<_> = windows.iter().map(|w| format!("w{w}")).collect();
        self.info_dialog = Some(
            InfoDialog::new(
                &format!("Transcript {} (Up/Down to scroll)", names.join(", ")),
                &steno.transcript_text(&windows),
            )
            .with_size(110, 40)
            .scrollable(),
        );
    }

    pub(super) fn expand_work_arc(&mut self) {
        let Some(row) = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id))
        else {
            return;
        };
        if let Some(steno) = arc::steno::arc(row) {
            let failed = if arc::steno::read_failed(row) {
                " (last read failed; showing the last good arc)"
            } else {
                ""
            };
            let mut text = format!(
                "Work arc: {}{failed}, {}\nFrom the stenographer's record, no model call; checked statements, not independent verification.\nWritten: {}\nFile: {}\n",
                steno.status().label(),
                steno.covered,
                steno
                    .at
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S %:z"),
                steno.path.display(),
            );
            for (label, value) in steno.lines.labelled() {
                text.push_str(&format!("\n{label}: {value}\n"));
            }
            self.info_dialog = Some(
                InfoDialog::new("Work arc (Up/Down to scroll)", &text)
                    .with_size(90, 30)
                    .scrollable(),
            );
            return;
        }
        let mut text = format!(
            "Work arc: {}\nDerived orientation, not independent verification.\nLast attempt: {}\n",
            arc::projection(row).label(),
            row.work_arc.cost.label()
        );
        if let Some(usage) = &row.work_arc.last_attempt_usage {
            text.push_str(&format!("Latest attempt usage: {usage}\nCosts are catalog estimates, not provider billing.\n"));
        }
        if let Some(record) = arc::visible_record(row) {
            let time = |at: Option<chrono::DateTime<chrono::Utc>>| {
                at.map_or("unknown".into(), |at| {
                    at.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S %:z")
                        .to_string()
                })
            };
            for (index, (label, value)) in [
                ("Goal", &record.arc.goal),
                ("Now", &record.arc.now),
                ("Remaining", &record.arc.remaining),
                ("Next", &record.arc.next),
            ]
            .into_iter()
            .enumerate()
            {
                text.push_str(&format!("\n{label}: {value}\n"));
                if let Some(document) = &row.work_arc.document {
                    let field = &document.fields[index];
                    let carried =
                        if row.agent_session_id.as_deref() != Some(field.source.pi_id.as_str()) {
                            " (carried forward)"
                        } else {
                            ""
                        };
                    text.push_str(&format!(
                        "Observed: {} | Changed: {}\nSource: {} / {}{carried}\n",
                        time(field.observed_at),
                        time(field.changed_at),
                        field.source.pi_id,
                        field.source.leaf
                    ));
                }
            }
            text.push_str(&format!(
                "\nCovered: {}\nSelected route: {}\nActual: {}/{}\nUsage: {}\nLeaf: {}",
                time(Some(record.at)),
                record.selected_route,
                record.provider,
                record.model,
                record
                    .usage
                    .as_ref()
                    .map_or("unknown".into(), |v| v.to_string()),
                record.identity.leaf
            ));
            if let Some(storage) = self.storages.get(&row.source_profile) {
                match storage.work_arc_history(row, 8) {
                    Ok(history) => {
                        text.push_str("\n\nRecent history (latest first, at most 8; older revisions retained):");
                        for document in history {
                            let record = document.record;
                            text.push_str(&format!(
                                "\n{} | {} / {}\nGoal: {} | Now: {}\nRemaining: {} | Next: {}",
                                time(Some(record.at)),
                                record.identity.pi_id,
                                record.identity.leaf,
                                record.arc.goal,
                                record.arc.now,
                                record.arc.remaining,
                                record.arc.next
                            ));
                        }
                    }
                    Err(error) => text.push_str(&format!("\nHistory unavailable: {error}")),
                }
            }
        }
        self.info_dialog = Some(
            InfoDialog::new("Work arc (Up/Down to scroll)", &text)
                .with_size(90, 30)
                .scrollable(),
        );
    }

    /// Reloads rebuild every row from disk, which drops the arc read for it. The slot is
    /// copied whole: it is tagged with the conversation it was read for, so a row now in
    /// another conversation cannot show it (`steno::arc`), and `prime_steno_arcs` looks the
    /// new conversation up before the next draw.
    pub(super) fn keep_steno_arcs(&self, next: &mut indexmap::IndexMap<String, Instance>) {
        for row in next.values_mut() {
            if let Some(previous) = self.instances.get(&row.id) {
                row.steno.clone_from(&previous.steno);
            }
        }
    }

    /// Looks up, under the live root, every row whose current conversation has not been
    /// looked up yet, at most `cap` of them. Run right after a snapshot is applied, which
    /// precedes the next draw: on start (the first snapshot) that is every row, so each pane's
    /// band height is settled before it is first drawn and pre-sized; later it is only new rows
    /// and rows whose conversation id changed. True when a row changed.
    pub(super) fn prime_steno_arcs(&mut self, cap: usize) -> bool {
        let Some(root) = self.work_arc_refresh.steno_root.clone() else {
            return false;
        };
        let pending: Vec<String> = self
            .instances
            .values()
            .filter(|row| steno_swept_row(row) && !arc::steno::checked(row))
            .take(cap)
            .map(|row| row.id.clone())
            .collect();
        if pending.is_empty() {
            return false;
        }
        // One listing of the live root for the whole pass, not one per row.
        let live = arc::steno::LiveListing::list(&root);
        let mut changed = false;
        for id in pending {
            if let Some(row) = self.instances.get_mut(&id) {
                changed |= arc::steno::refresh_listed(row, &live);
            }
        }
        changed
    }

    /// Re-reads the selected session's stenographer arc, at most every two seconds.
    fn tick_steno_arc(&mut self) -> bool {
        let Some(row) = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id))
        else {
            return false;
        };
        // A conversation not looked up yet (the id just changed) is read at once.
        if arc::steno::checked(row)
            && self
                .work_arc_refresh
                .steno_checked
                .as_ref()
                .is_some_and(|(id, at)| id == &row.id && at.elapsed() < Duration::from_secs(2))
        {
            return false;
        }
        let id = row.id.clone();
        self.work_arc_refresh.steno_checked = Some((id.clone(), Instant::now()));
        self.refresh_steno_row(&id)
    }

    /// Re-reads one row's arc for its current conversation (see `steno::refresh`): a file
    /// that cannot be read keeps the last good arc of the same conversation, labelled stale
    /// and "last read failed"; a missing file drops it. True when the row changed.
    pub(super) fn refresh_steno_row(&mut self, id: &str) -> bool {
        let Some(root) = self.work_arc_refresh.steno_root.clone() else {
            return false;
        };
        self.instances
            .get_mut(id)
            .is_some_and(|row| arc::steno::refresh(row, &root))
    }

    /// The pane pre-sizer reads the band height of every row, not only the selected one, so a
    /// row's arc is loaded before it is selected: otherwise selecting it would grow the band
    /// and resize its pane. A few unselected rows per second, round-robin; reads only.
    ///
    /// Rows never looked up for their current conversation come first, every tick: after the
    /// priming pass that runs on each snapshot these are only rows whose conversation id
    /// changed in place. The round-robin then re-reads rows already shown, so an arc that
    /// appears, changes or goes away later is picked up within seconds; that is the one
    /// resize such a row gets, and it happens only when its arc really appears or disappears.
    fn sweep_steno_rows(&mut self) -> bool {
        let changed = self.prime_steno_arcs(STENO_PENDING_PER_TICK);
        if self
            .work_arc_refresh
            .steno_swept
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return changed;
        }
        self.work_arc_refresh.steno_swept = Some(Instant::now());
        self.sweep_steno_rows_in(4) | changed
    }

    pub(super) fn sweep_steno_rows_in(&mut self, budget: usize) -> bool {
        let ids: Vec<String> = self
            .instances
            .values()
            .filter(|row| steno_swept_row(row))
            .filter(|row| self.selected_session.as_deref() != Some(row.id.as_str()))
            .map(|row| row.id.clone())
            .collect();
        if ids.is_empty() {
            return false;
        }
        let mut changed = false;
        for _ in 0..budget.min(ids.len()) {
            let id = &ids[self.work_arc_refresh.steno_cursor % ids.len()];
            self.work_arc_refresh.steno_cursor =
                (self.work_arc_refresh.steno_cursor + 1) % ids.len();
            changed |= self.refresh_steno_row(id);
        }
        changed
    }

    pub(crate) fn tick_work_arc(&mut self) -> bool {
        let invalidated = self.work_arc_refresh.target.as_ref().is_some_and(|before| {
            self.selected_session.as_deref() != Some(&before.id)
                || !self
                    .get_instance(&before.id)
                    .is_some_and(|row| unchanged(row, before))
        });
        if invalidated {
            self.invalidate_work_arc_selection();
        }
        let mut changed = self.tick_steno_arc() | self.sweep_steno_rows() | invalidated;
        while let Ok(update) = self.work_arc_refresh.updates.try_recv() {
            if let Some(row) = self.instances.get_mut(&update.before.id).filter(|row| {
                unchanged(row, &update.before)
                    && (row.work_arc == update.before.work_arc
                        || update
                            .state
                            .as_ref()
                            .is_some_and(|state| state == &row.work_arc))
            }) {
                if let Some(state) = update.state {
                    row.work_arc = state;
                }
                row.work_arc_status = Some(
                    if self.selected_session.as_deref() != Some(&row.id)
                        && update.status == ArcStatus::Current
                    {
                        ArcStatus::Stale
                    } else {
                        update.status
                    },
                );
                changed = true;
            }
        }
        if self
            .work_arc_refresh
            .task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return changed;
        }
        self.work_arc_refresh.task = None;
        let Some(row) = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id))
        else {
            return changed;
        };
        if arc::steno::arc(row).is_some()
            || !row.work_arc_enabled
            || row.work_arc.consent_version != arc::CONSENT_VERSION
            || !arc::supported(row)
        {
            return changed;
        }
        if self
            .work_arc_refresh
            .checked
            .as_ref()
            .is_some_and(|(id, at)| id == &row.id && at.elapsed() < Duration::from_secs(5))
        {
            return changed;
        }
        let row = row.clone();
        if let Some(current) = self.instances.get_mut(&row.id) {
            current.work_arc_status = Some(if arc::visible_record(current).is_some() {
                ArcStatus::Stale
            } else {
                ArcStatus::Loading
            });
        }
        changed = true;
        self.work_arc_refresh.target = Some(row.clone());
        self.work_arc_refresh.checked = Some((row.id.clone(), Instant::now()));
        self.work_arc_refresh.invalidated = tokio_util::sync::CancellationToken::new();
        self.work_arc_refresh.task = Some(tokio::spawn(refresh(
            row,
            self.work_arc_refresh.sender.clone(),
            self.work_arc_refresh.invalidated.clone(),
        )));
        changed
    }
}

/// Rows whose arc is kept loaded in the background: those that can have one and that the
/// pane pre-sizer can size. Archived and trashed rows are not sized, so they are not read.
fn steno_swept_row(row: &Instance) -> bool {
    arc::steno::readable(row) && !row.is_archived() && !row.is_trashed()
}

/// An open cited-window popup: the row and conversation it was opened from, and that arc.
pub(in crate::tui) struct StenoWindows {
    row: String,
    key: arc::steno::ArcKey,
    arc: arc::StenoArc,
    windows: Vec<u32>,
}
