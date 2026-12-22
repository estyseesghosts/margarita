//! The event loop: select on input, updates, effects and deadlines,
//! then update and draw.

use super::super::screen::Route;
use crate::app::shell::persist::Flush;

use std::sync::Arc;

use std::time::Duration;

use std::time::Instant;

use anyhow::Context;

use anyhow::Result;

use crossterm::event::Event;

use crossterm::event::EventStream;

use crossterm::event::KeyCode;

use crossterm::event::KeyEvent;

use crossterm::event::KeyEventKind;

use crossterm::event::KeyModifiers;

use crossterm::event::MouseEventKind;

use identity::LocationKey;

use identity::ServerId;

use identity::SessionKey;

use ratatui::DefaultTerminal;

use runtime::ServerSnapshot;

use tokio::sync::broadcast::error::RecvError;

use tokio::sync::broadcast::error::TryRecvError;

use crate::service::ClientService;

use super::draw;
use super::effects::handle::Joined;
use super::effects::Effects;
use super::event_needs_draw;

use super::select_launch_server;
use super::App;
use super::CtrlC;
use super::NewModelSource;

/// Outcome for a closed update channel: a stopped client service is an
/// error, not a silent exit. `main` prints it after the terminal drops.
pub(super) fn service_stopped_error() -> anyhow::Error {
    crate::log::append("event loop ended: update stream closed");
    anyhow::anyhow!("the client service stopped unexpectedly")
}

/// Grace granted to the exit flush before effects are aborted
/// (audit2 #113): a 2-second base plus 50 ms per flushed draft/model
/// write, capped at 10 seconds. A write blocked on the storage
/// queue drains as the worker works through queued entries, so the
/// budget scales with how much was flushed instead of being a flat
/// 2 seconds that a full queue could outlast.
pub(super) fn exit_flush_grace(flushed_writes: usize) -> Duration {
    let millis = 2_000u64
        .saturating_add((flushed_writes as u64).saturating_mul(50))
        .min(10_000);
    Duration::from_millis(millis)
}

#[expect(
    clippy::too_many_arguments,
    reason = "run threads the event loop's independent inputs from entry without a bag struct"
)]
pub(crate) async fn run(
    terminal: &mut DefaultTerminal,
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launch: crate::startup::Conversation,
    storage: storage_redb::StorageHandle,
    attachments: std::path::PathBuf,
    signals: Option<crate::signals::TerminalSignals>,
) -> Result<()> {
    let mut app = App::new(launch.session.as_ref(), Some(storage));
    // The attachment cache lives beside the redb store and is bounded at
    // every open: an old entry is evicted before it can be restored by
    // mistake, and the directory never grows without limit.
    let attachment_store = crate::draft_store::AttachmentStore::open(attachments);
    if let Ok(eviction) = attachment_store.evict(crate::draft_store::now_ms()) {
        if eviction.entries > 0 {
            crate::log::append(&format!(
                "evicted {} attachment entries ({} bytes)",
                eviction.entries, eviction.bytes
            ));
        }
    }
    app.persistence.attachments = Some(attachment_store);
    app.overview.working_directory = location.as_str().to_owned();
    app.catalog.home = Some((location.clone(), server));
    app.catalog.new_choice_target = app.catalog.home.clone();
    // A blank launch still owns the selected server: overview creation and
    // restart recovery capture their navigation intent against it.
    if launch.overview {
        app.screen.route = Route::Overview;
        app.screen.fresh = false;
    }
    if let Some(notice) = launch.notice {
        app.notice_info(notice);
    }
    select_launch_server(&mut app, service, server);
    if let Some(model) = launch.model {
        if let Some(session) = &launch.session {
            app.composer.pending_model_saves.insert(session.clone());
            app.composer.pending_models.insert(session.clone(), model);
        } else {
            app.catalog.new_choice.model = Some(model);
            app.catalog.new_choice.model_source = NewModelSource::Cli;
        }
    }
    let mut events = EventStream::new();
    let mut updates = service.subscribe();
    let mut effects = Effects::new();
    run_loop(
        &mut app,
        terminal,
        service,
        server,
        location,
        launch.prompt.map(|prompt| (launch.session.clone(), prompt)),
        &mut events,
        &mut updates,
        &mut effects,
        signals,
    )
    .await
}

/// The event loop behind `run`, over an injected event stream and
/// update receiver so tests can drive a real error exit (a closed
/// update channel) with a draft outstanding. `run` supplies the
/// terminal's crossterm event stream and the service subscription.
#[expect(
    clippy::too_many_arguments,
    reason = "run_loop takes the terminal, event stream and service subscription separately, so tests can inject a closed update channel"
)]
pub(super) async fn run_loop<B, E>(
    app: &mut App,
    terminal: &mut ratatui::Terminal<B>,
    service: &mut ClientService,
    server: ServerId,
    location: LocationKey,
    launched_prompt: Option<(Option<SessionKey>, String)>,
    events: &mut E,
    updates: &mut tokio::sync::broadcast::Receiver<Arc<ServerSnapshot>>,
    effects: &mut Effects,
    mut signals: Option<crate::signals::TerminalSignals>,
) -> Result<()>
where
    B: ratatui::backend::Backend + std::io::Write,
    B::Error: std::error::Error + Send + Sync + 'static,
    E: futures_util::StreamExt<Item = std::io::Result<Event>> + Unpin,
{
    app.refresh(service, server).await;
    app.refresh_open_form(service, effects);
    let mut resumed_prompt = None;
    if let Some((session, prompt)) = launched_prompt {
        if let Some(session) = session {
            resumed_prompt = Some((session, prompt));
        } else {
            app.overview.editor.set_text(prompt);
            app.overview.literal = true;
            app.overview.focused = true;
            let outcome = super::update::overview::overview_key(
                &mut app.overview,
                &mut app.conversation,
                &mut app.screen,
                &mut app.catalog,
                &mut app.dispatches,
                service,
                effects,
                server,
                &location,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            )
            .await;
            match outcome {
                Ok(super::update::overview::OverviewOutcome::Open(session)) => {
                    if let Err(error) = app.open_with_effects(service, effects, session) {
                        app.notice_error(error.to_string());
                    }
                }
                Ok(_) => {}
                Err(error) => app.notice_error(error.to_string()),
            }
        }
    }
    let mut needs_draw = true;
    let mut loop_reason = "user exit";
    let mut exit_error: Option<anyhow::Error> = None;
    #[cfg(unix)]
    let mut signal_exit = false;
    #[cfg(unix)]
    let mut terminal_ready = true;
    #[cfg(unix)]
    let enhanced = signals
        .as_ref()
        .is_some_and(crate::signals::TerminalSignals::enhanced);
    loop {
        super::persist::flush_due(&mut app.persistence, &mut app.composer, effects, Flush::Due);
        super::persist::flush_pending_models(&app.persistence, &mut app.composer, effects);
        app.drive_new_location(service, effects);
        app.drain_pending_effects(effects);
        if resumed_prompt
            .as_ref()
            .is_some_and(|(session, _)| app.conversation.session.as_ref() == Some(session))
        {
            if let Some((session, prompt)) = resumed_prompt.take() {
                if let Some(epoch) = app
                    .conversation
                    .snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.epoch)
                {
                    if let Err(error) = app
                        .stage_initial_prompt(
                            service,
                            session,
                            epoch,
                            prompt,
                            super::operations::Interpretation::Literal,
                        )
                        .await
                    {
                        app.notice_error(error.to_string());
                    }
                }
            }
        }
        if let Err(error) = app.send_new_prompt(service, effects).await {
            app.notice_error(error.to_string());
            needs_draw = true;
        }
        app.retire_notice();
        #[cfg(unix)]
        let draw_needed = std::mem::take(&mut needs_draw) && terminal_ready;
        #[cfg(not(unix))]
        let draw_needed = std::mem::take(&mut needs_draw);
        if draw_needed {
            if let Err(error) = draw(terminal, app) {
                loop_reason = "draw failed";
                exit_error = Some(error);
                break;
            }
        }
        tokio::select! {
            () = live_redraw(app.next_wakeup()) => {
                needs_draw = true;
            }
            () = draft_deadline(app.persistence.next_draft_deadline()) => {
                // The loop top flushes due drafts; a draft deadline is
                // storage work, never a reason to repaint by itself.
            }
            event = events.next() => {
                let Some(event) = event else {
                    loop_reason = "input stream ended";
                    break;
                };
                let event = match event.context("read terminal input") {
                    Ok(event) => event,
                    Err(error) => {
                        loop_reason = "input read failed";
                        exit_error = Some(error);
                        break;
                    }
                };
                if event_needs_draw(&event) {
                    needs_draw = true;
                }
                match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                            match app.ctrl_c(service, effects).await {
                                Ok(CtrlC::Exit) => break,
                                Ok(CtrlC::Handled) => {}
                                Err(error) => app.notice_error(error.to_string()),
                            }
                            continue;
                        }
                        app.disarm_exit();
                        if let Err(error) = app.key(service, effects, server, &location, key).await {
                            app.notice_error(error.to_string());
                        }
                        super::update::composer::request_mention_files(
                            &app.conversation,
                            &mut app.composer,
                            service,
                            effects,
                        );
                    }
                    Event::Mouse(mouse) if mouse.kind != MouseEventKind::Moved => {
                        app.mouse(service, effects, mouse).await;
                    }
                    Event::Paste(text) => {
                        super::update::composer::paste(
                            &mut app.screen,
                            &mut app.changes,
                            &mut app.composer,
                            &mut app.persistence,
                            &mut app.overview,
                            &app.dispatches,
                            &app.conversation,
                            service,
                            &text,
                        )
                        .await
                    }
                    Event::FocusGained => {
                        app.connection.focused = true;
                        needs_draw = true;
                    }
                    Event::FocusLost => {
                        app.connection.focused = false;
                    }
                    Event::Resize(..) => {
                        app.conversation.selection = None;
                    }
                    _ => {}
                }
            }
            update = updates.recv() => {
                match update {
                    Ok(_) | Err(RecvError::Lagged(_)) => {
                        // A streaming turn emits bursts of updates. Every one
                        // already queued describes state the next refresh
                        // reads anyway, so one refresh and one frame cover
                        // them all instead of a repaint per delta.
                        let mut closed = false;
                        loop {
                            match updates.try_recv() {
                                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                                Err(TryRecvError::Empty) => break,
                                Err(TryRecvError::Closed) => {
                                    closed = true;
                                    break;
                                }
                            }
                        }
                        if closed {
                            loop_reason = "update stream closed";
                            exit_error = Some(service_stopped_error());
                            break;
                        }
                        app.refresh(service, server).await;
                        app.drain_pending_effects(effects);
                    app.refresh_open_form(service, effects);
                        if std::mem::take(&mut app.connection.refresh_dirty) {
                            needs_draw = true;
                        }
                    }
                    Err(RecvError::Closed) => {
                        loop_reason = "update stream closed";
                        exit_error = Some(service_stopped_error());
                        break;
                    }
                }
            }
            Some(result) = effects.join_any_with_id(), if !effects.is_empty() => {
                match result {
                    Ok(Joined::Main(task, completion)) => {
                        app.dispatches.take(task);
                        app.complete(service, completion).await;
                        app.drain_pending_effects(effects);
                        needs_draw = true;
                    }
                    Ok(Joined::Local(task, local)) => {
                        app.dispatches.take(task);
                        app.complete_local(service, effects, local).await;
                        app.drain_pending_effects(effects);
                        needs_draw = true;
                    }
                    Err(error) => {
                        app.task_failed(&error);
                        // A failed effect may only have changed the notice,
                        // but that notice must reach the screen.
                        needs_draw = true;
                    }
                }
                app.refresh(service, server).await;
                app.drain_pending_effects(effects);
                    app.refresh_open_form(service, effects);
            }
            event = next_signal(&mut signals) => {
                let Some(event) = event else {
                    continue;
                };
                #[cfg(unix)]
                match event {
                    crate::signals::SignalEvent::Terminate
                    | crate::signals::SignalEvent::Hangup => {
                        crate::signals::restore_stdout(enhanced);
                        loop_reason = "terminated by signal";
                        signal_exit = true;
                        break;
                    }
                    crate::signals::SignalEvent::Suspend => {
                        crate::signals::restore_stdout(enhanced);
                        terminal_ready = false;
                        if let Err(error) = crate::signals::suspend_process() {
                            crate::log::append(&format!("suspend failed: {error}"));
                            // Never stopped, so no SIGCONT will arrive.
                            if let Err(error) = crate::signals::setup_stdout(enhanced) {
                                loop_reason = "terminal resume failed";
                                exit_error = Some(error.into());
                                break;
                            }
                            drop(terminal.clear());
                            terminal_ready = true;
                            needs_draw = true;
                        }
                    }
                    crate::signals::SignalEvent::Resume => {
                        if terminal_ready {
                            // Stopped from outside with SIGSTOP: undo the
                            // old setup first, or the keyboard flags stack.
                            crate::signals::restore_stdout(enhanced);
                        }
                        if let Err(error) = crate::signals::setup_stdout(enhanced) {
                            loop_reason = "terminal resume failed";
                            exit_error = Some(error.into());
                            break;
                        }
                        if let Err(error) = terminal.clear() {
                            crate::log::append(&format!(
                                "terminal clear after resume failed: {error}"
                            ));
                        }
                        terminal_ready = true;
                        needs_draw = true;
                    }
                }
                #[cfg(not(unix))]
                let _ = event;
            }
        }
    }
    crate::log::append(&format!("event loop ended: {loop_reason}"));
    // Flush pending drafts (bounded, so a quick exit cannot hang) before
    // retiring unfinished operations; the registry stops its client
    // workers after the terminal is restored. The grace scales with
    // the number of writes flushed (see `exit_flush_grace`); writes
    // already queued in storage survive an abort, but a write still
    // blocked on sending into a full queue does not, so a timeout
    // with writes outstanding is logged instead of silent. Every exit
    // reaches this flush, including failure exits carrying an error.
    #[cfg(unix)]
    let grace_override = signal_exit.then(|| Duration::from_secs(2));
    #[cfg(not(unix))]
    let grace_override = None;
    super::persist::flush_on_exit(
        &mut app.persistence,
        &mut app.composer,
        effects,
        grace_override,
    )
    .await;
    match exit_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Waits for the next draft-save deadline, or forever when none is due.
/// Kept separate from `live_redraw` so a storage deadline never forces
/// a repaint the way a visual wakeup does.
async fn draft_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
        None => std::future::pending().await,
    }
}

async fn live_redraw(interval: Option<Duration>) {
    match interval {
        Some(interval) => tokio::time::sleep(interval).await,
        None => std::future::pending().await,
    }
}

/// Waits for the next signal, or forever when the loop was built without
/// signal handling (tests) or on a non-Unix platform.
async fn next_signal(
    signals: &mut Option<crate::signals::TerminalSignals>,
) -> Option<crate::signals::SignalEvent> {
    #[cfg(unix)]
    if let Some(signals) = signals {
        return Some(signals.next().await);
    }
    #[cfg(not(unix))]
    let _ = signals;
    std::future::pending().await
}
