//! Phase 0 referee tests for unconfirmed transcript defects.
//!
//! Each asserts the correct behavior and is ignored with its deficiency
//! id, so the suite stays green until the owning phase fixes the cause.
//! Running one by name with `--ignored` reproduces the defect.

use std::sync::Arc;

use identity::BindingRevision;
use identity::ConnectionEpoch;
use identity::OperationTarget;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use runtime::ActiveConversation;
use runtime::ServerSnapshot;

use super::transcript_inputs_changed;

/// A snapshot whose only varying input is the history bound the
/// transcript header and at-oldest state read.
fn snapshot(older_available: bool) -> Arc<ServerSnapshot> {
    let server = ServerId::from_uuid(uuid::Uuid::from_u128(1));
    let key = SessionKey::new(server, SessionId::try_new("ses_gate").expect("session id"));
    Arc::new(ServerSnapshot {
        server,
        epoch: ConnectionEpoch::INITIAL,
        status: runtime::ConnectionStatus::Ready,
        version: None,
        server_now_ms: 0,
        sessions: Arc::from(Vec::new()),
        resources: Arc::from(Vec::new()),
        models: Arc::from(Vec::new()),
        agents: Arc::from(Vec::new()),
        commands: Arc::from(Vec::new()),
        mcp_servers: Arc::from(Vec::new()),
        location_catalogs: Arc::from(Vec::new()),
        capabilities: runtime::Capabilities::default(),
        prompt_policy: harness_api::PromptPolicy::default(),
        inbox: Arc::from(Vec::new()),
        compaction: None,
        goal: Default::default(),
        revert_phase: None,
        jobs: Default::default(),
        queue: None,
        turn_work: None,
        live: None,
        live_revision: 0,
        active: Some(Arc::new(ActiveConversation {
            target: OperationTarget::new(
                key.clone(),
                BindingRevision::INITIAL,
                ConnectionEpoch::INITIAL,
            ),
            key,
            items: projection::TranscriptRows::new(),
            older_available,
            usage: Arc::default(),
            responses: Arc::default(),
            requires_reconciliation: false,
        })),
        permissions: Arc::from(Vec::new()),
        forms: Arc::from(Vec::new()),
        location_forms: Arc::from(Vec::new()),
        shell_outputs: Arc::from(Vec::new()),
        last_error: None,
        transcript_revision: 0,
        sessions_revision: 0,
        resources_revision: 0,
        interactions_revision: 0,
        inbox_revision: 0,
        catalog_revision: 0,
        child_activity: Default::default(),
        diagnostics: Arc::from(Vec::new()),
        shell_output_revision: 0,
        connection_revision: 0,
        publication_revision: 0,
    })
}

#[test]
#[ignore = "D1: a store change that only flips older_available/history_loaded still reaches the applied view"]
fn a_history_bounds_flip_reaches_the_transcript_gate() {
    let previous = snapshot(false);
    let next = snapshot(true);
    assert!(
        transcript_inputs_changed(Some(&previous), Some(&next)),
        "flipping older_available must re-apply the transcript view"
    );
}
