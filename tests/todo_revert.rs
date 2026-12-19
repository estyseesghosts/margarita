//! A revert boundary keeps the last completed todo list before it.
//!
//! The projection's boundary accessor walks the items in order and stops at
//! the boundary message, so a list completed before a revert survives while
//! later lists only count when no boundary is set. This mirrors the
//! store-to-projection path the application uses; the painted rows themselves
//! are covered by the transcript crate's own tests.

use std::collections::BTreeMap;

use conversations::ConversationStore;
use harness_api::AssistantContent;
use harness_api::ContentPart;
use harness_api::ConversationEntry;
use harness_api::ConversationTime;
use harness_api::DataValue;
use harness_api::EntryContent;
use harness_api::ItemId;
use harness_api::MessageId;
use harness_api::ToolCall;
use harness_api::ToolKind;
use harness_api::ToolState;
use identity::ServerId;
use identity::SessionId;
use identity::SessionKey;
use projection::Projection;

/// One fixed session identity, the same shape the replay harness uses.
#[must_use]
fn session_key() -> SessionKey {
    SessionKey::new(
        ServerId::from_uuid(uuid::Uuid::from_u128(
            0x7d3d_1049_0000_0000_0000_0000_0000_0002,
        )),
        SessionId::try_new("ses_todo").expect("fixture session id"),
    )
}

/// A todo tool call, completed, carrying `input` as its whole argument.
fn domain_tool(id: &str, input: DataValue) -> ToolCall {
    ToolCall {
        delegate: None,
        input_target: Default::default(),
        title: None,
        summary: None,
        kind: ToolKind::Todo,
        id: id.into(),
        name: "todowrite".into(),
        executed: true,
        state: ToolState::Completed {
            output: None,
            input,
            content: Vec::new(),
            metadata: DataValue::Null,
        },
        time: ConversationTime::default(),
        children: Vec::new(),
        changes: Vec::new(),
    }
}

/// The todo tool's argument shape: `{"todos": [{"content": …, "status": …}]}`.
fn todos_input(items: &[(&str, &str)]) -> DataValue {
    DataValue::Object(BTreeMap::from([(
        "todos".to_owned(),
        DataValue::Sequence(
            items
                .iter()
                .map(|(text, status)| {
                    DataValue::Object(BTreeMap::from([
                        ("content".to_owned(), DataValue::Text((*text).to_owned())),
                        ("status".to_owned(), DataValue::Text((*status).to_owned())),
                    ]))
                })
                .collect(),
        ),
    )]))
}

/// One assistant message whose only part is the todo call.
fn todo_entry(session: &SessionKey, id: &str, input: DataValue) -> ConversationEntry {
    let call = domain_tool(&format!("call_{id}"), input);
    let item = ItemId::try_new(session.clone(), None, id).expect("item id");
    let message = MessageId::try_new(session.clone(), id).expect("message id");
    ConversationEntry::new(
        item,
        Some(message),
        ConversationTime {
            created: Some(1.0),
            ..ConversationTime::default()
        },
        EntryContent::Assistant(Box::new(AssistantContent {
            part_ids: Vec::new(),
            agent: None,
            model: None,
            parts: vec![ContentPart::Tool(Box::new(call))],
            finish: None,
            raw_finish: None,
            error: None,
            cost: None,
            usage: None,
        })),
    )
    .expect("entry")
}

#[test]
fn a_revert_boundary_keeps_the_last_completed_todo_list_before_it() {
    let session = session_key();
    let first = todo_entry(
        &session,
        "msg_todo_first",
        todos_input(&[("one", "completed"), ("two", "pending")]),
    );
    let boundary = todo_entry(
        &session,
        "msg_todo_boundary",
        todos_input(&[("three", "in_progress")]),
    );
    let later = todo_entry(&session, "msg_todo_later", todos_input(&[]));
    let mut store = ConversationStore::new(session.clone());
    store
        .apply_snapshot(store.snapshot_ticket(), vec![first, boundary, later])
        .expect("snapshot");
    let mut projection = Projection::new(session.clone());
    projection.refresh(&store);

    let boundary_id = MessageId::try_new(session, "msg_todo_boundary").expect("message id");
    let before = projection
        .todos(Some(&boundary_id))
        .expect("the first list survives the boundary");
    let texts: Vec<&str> = before.iter().map(|item| item.text.as_str()).collect();
    assert_eq!(texts, ["one", "two"]);
    assert_eq!(
        projection.todos(None),
        Some(&[][..]),
        "the later empty list is still the latest answer without a boundary"
    );
}
