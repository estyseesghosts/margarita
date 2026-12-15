//! Terminal input routing: one key reaches the route that owns it.
//!
//! The router translates a key or mouse event into exactly one route
//! handler. It owns no presentation state and never looks up a completion's
//! target from the current route.

use crate::app::shell::effects::Effects;
use anyhow::Result;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use identity::LocationKey;
use identity::ServerId;

use crate::service::ClientService;

use super::App;
use super::Route;

impl App {
    pub(super) async fn key(
        &mut self,
        service: &mut ClientService,
        effects: &mut Effects,
        server: ServerId,
        location: &LocationKey,
        key: KeyEvent,
    ) -> Result<()> {
        // Any key other than Esc disarms double-esc draft clearing. The
        // loop's disarm_exit also covers this, but direct key() callers
        // (tests, ctrl_c path) need the same rule here.
        if key.code != KeyCode::Esc {
            self.composer.esc_armed = None;
        }
        if matches!(self.screen.route, Route::Search(_) | Route::Export(_)) {
            return self.overlay_key(service, effects, key).await;
        }
        if matches!(
            self.screen.route,
            Route::Question(_) | Route::Catalog(_) | Route::Permission(_) | Route::Requests
        ) {
            return self.permissions_key(service, effects, key).await;
        }
        if matches!(
            self.screen.route,
            Route::Queue
                | Route::Review(_)
                | Route::Usage
                | Route::History(_)
                | Route::Plan(_)
                | Route::Rewind(_)
        ) {
            return self.overlay_key(service, effects, key).await;
        }
        if key.code == KeyCode::F(1) {
            self.screen.open_help();
            return Ok(());
        }
        if matches!(self.screen.route, Route::Help | Route::Status) {
            return self.overlay_key(service, effects, key).await;
        }
        if key.code == KeyCode::F(2) {
            self.toggle_overview(service);
            return Ok(());
        }
        if matches!(self.screen.route, Route::Overview) {
            return self
                .overview_key(service, effects, server, location, key)
                .await;
        }
        if matches!(self.screen.route, Route::Jobs) {
            return self.jobs_key(service, effects, key).await;
        }
        if self.side_panel_key(service, effects, key).await? {
            return Ok(());
        }
        self.composer_key(service, effects, key).await
    }
}
