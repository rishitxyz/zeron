use super::*;
use std::{cell::RefCell, rc::Rc};
use zgx_script::testing::TestApp;

fn test_app() -> (TestApp, Rc<RefCell<Vec<Json>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let app = TestApp::new(|runtime| {
        let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/t3.luau");
        let host = crate::plugins::lend_design_system(ScriptHost::new(runtime, &entry).limits(crate::script_limits()), &entry);
        host.shared("t3.connection", json_value(&json!({"ready":true})));
        host.shared(
            "t3.projects",
            json_value(&json!([{
                "id":"p", "name":"My project", "path":"/project", "here":true,
                "sessions":[{"id":"a","title":"Test chat","mode":"approval-required"}]
            }])),
        );
        host.shared(
            "t3.catalog",
            json_value(&json!({
                "models":[{"value":"codex/model","slug":"model","label":"Model","harness":"codex"}],
                "harnesses":[{"id":"codex","label":"Codex","mark":"openai"}]
            })),
        );
        host.async_action("t3.folder", |_| async { Ok(Value::from("/tmp/example")) });
        host.action("t3.open", |_| {});
        host.action("t3.refresh", |_| {});
        let calls = calls.clone();
        host.async_action("t3.command", move |v| {
            calls.borrow_mut().push(serde_json::from_str::<Json>(&v.to_json()).unwrap());
            let attached = calls.borrow().last().unwrap().get("files").is_some();
            let op = calls.borrow().last().unwrap()["op"].clone();
            async move {
                if op == "addproject" {
                    Ok(json_value(&json!({"id":"p"})))
                } else if op == "archived" {
                    Ok(json_value(
                        &json!({"chats":[{"id":"z","project":"p","title":"Previous work"}]}),
                    ))
                } else if attached {
                    Err("Upload failed".to_string())
                } else {
                    Ok(Value::Nil)
                }
            }
        });
        host
    });
    app.ui.scene.borrow_mut().resize(1200., 800.);
    app.frames(45);
    assert_eq!(app.error(), None);
    (app, calls)
}

#[test]
fn provider_questions_keep_the_normal_draft_separate() {
    let (mut app, calls) = test_app();
    app.click("role:button \"Test chat\"");
    let chat = app.host.shared("t3.chat", Value::Nil);
    let mut state = json!({"id":"a","model":{"instanceId":"codex","model":"model"},"run":"r"});
    chat.set(json_value(&state));
    app.frames(40);
    let editor = app.find("role:textbox").unwrap();
    app.fill("role:textbox", "later");
    state["input"] = json!({"requestId":"req","questions":[
        {"id":"q1","header":"Color","question":"Which color?","options":[{"label":"Blue","description":"Ocean","value":"b"}]},
        {"id":"q2","header":"Name","question":"What name?","options":[]}
    ]});
    chat.set(json_value(&state));
    app.frames(35);
    assert!(app.tree().contains("Which color?"), "missing provider question");
    assert_eq!(app.ui.editor_within(editor).unwrap().editor.borrow().text().to_string(), "");
    app.click("role:button \"Next\"");
    app.frames(25);
    assert!(app.tree().contains("Which color?"));
    app.fill("role:textbox", "Custom");
    app.click("role:button \"Next\"");
    app.frames(35);
    assert!(app.tree().contains("What name?"));
    app.fill("role:textbox", "Sky");
    app.click("#chat-composer >> role:button \"Back\"");
    app.frames(35);
    app.click("role:button \"Next\"");
    app.frames(35);
    app.click("role:button \"Submit\"");
    app.frames(20);
    assert_eq!(
        calls.borrow()[0],
        json!({"op":"answer","thread":"a","request":"req","answers":{"q1":"Custom","q2":"Sky"}})
    );
    state["input"] = Json::Null;
    chat.set(json_value(&state));
    app.frames(35);
    assert_eq!(
        app.ui.editor_within(editor).unwrap().editor.borrow().text().to_string(),
        "later"
    );
    assert_eq!(app.error(), None);
}

#[test]
fn project_menu_renames_the_clicked_project() {
    let (mut app, calls) = test_app();
    let row = app.bounds("role:button \"My project\"");
    zgx_script::driver::right_click_at(&mut app.ui, (row.x + row.width / 2., row.y + row.height / 2.));
    app.frames(30);
    app.click("role:menuitem \"Rename project\"");
    app.frames(40);
    assert!(app.tree().contains("Project name"), "rename dialog never opened");
    app.fill("role:textbox \"Project name\"", "Next project");
    app.click("role:button \"Save\"");
    app.frames(30);
    assert_eq!(
        calls.borrow()[0],
        json!({"op":"renameproject","project":"p","title":"Next project"})
    );
    assert_eq!(app.error(), None);
}

#[test]
fn optional_choices_can_be_skipped_without_sending_a_message() {
    let (mut app, calls) = test_app();
    app.click("role:button \"Test chat\"");
    app.host.shared("t3.chat", Value::Nil).set(json_value(&json!({
        "id":"a","model":{"instanceId":"codex","model":"model"},
        "input":{"requestId":"req","questions":[{"id":"q","header":"Color","question":"Which color?",
        "required":false,"options":[{"label":"Blue","description":"Ocean"}]}]}
    })));
    app.frames(40);
    app.click("role:button \"Submit\"");
    app.frames(20);
    assert_eq!(
        calls.borrow()[0],
        json!({"op":"answer","thread":"a","request":"req","answers":{}})
    );
}

#[test]
fn provider_multi_select_uses_values_and_requires_the_minimum() {
    let (mut app, calls) = test_app();
    app.click("role:button \"Test chat\"");
    app.host.shared("t3.chat", Value::Nil).set(json_value(&json!({
        "id":"a","model":{"instanceId":"codex","model":"model"},
        "input":{"requestId":"req","questions":[{"id":"q","header":"Colors","question":"Which colors?",
        "multiSelect":true,"required":true,"minSelections":2,"options":[
        {"label":"Blue","description":"Ocean","value":"b"},{"label":"Red","description":"Fire","value":"r"}]}]}
    })));
    app.frames(40);
    app.click("role:checkbox \"Blue\"");
    app.frames(10);
    app.click("role:button \"Submit\"");
    app.frames(10);
    assert!(calls.borrow().is_empty());
    app.click("role:checkbox \"Red\"");
    app.frames(10);
    app.click("role:button \"Submit\"");
    app.frames(20);
    assert_eq!(calls.borrow()[0]["answers"], json!({"q":["b","r"]}));
    assert_eq!(app.error(), None);
}

#[test]
fn archive_loads_on_demand_and_restores_the_selected_chat() {
    let (mut app, calls) = test_app();
    assert!(calls.borrow().is_empty());
    app.click("role:button \"Restore from archive\"");
    app.frames(35);
    assert!(app.tree().contains("Previous work"), "archive did not load");
    app.click("role:option \"Previous work\"");
    app.frames(45);
    assert_eq!(calls.borrow()[1], json!({"op":"archive","thread":"z","archived":false}));
    assert_eq!(app.error(), None);
}

#[test]
fn t3_settings_and_project_controls_are_reachable() {
    let (mut app, calls) = test_app();
    app.click("role:button \"Add project\"");
    app.frames(30);
    assert_eq!(calls.borrow()[0], json!({"op":"addproject","path":"/tmp/example"}));
    app.click("role:button \"Settings\"");
    app.frames(30);
    assert!(app.tree().contains("Send with"));
    assert!(app.tree().contains("Conversation width"));
    app.click("role:button \"Done\"");
    app.frames(40);
    app.click("role:button \"Test chat\"");
    app.frames(35);
    assert_eq!(app.error(), None);
}

#[test]
fn dropped_files_follow_the_draft_and_survive_failed_uploads() {
    let (mut app, calls) = test_app();
    let page = app.bounds("#shell-page");
    let path = PathBuf::from("/tmp/zeron-drop/notes.md");
    app.ui.dispatch(zgx::input::InputEvent::FilesDrop {
        x: page.x + page.width / 2.,
        y: page.y + 50.,
        paths: vec![path.clone(), path.clone()].into(),
    });
    app.frames(30);
    assert!(app.tree().contains("notes.md"), "file dropped on the chat was lost");
    app.click("role:button \"Test chat\"");
    app.frames(30);
    assert!(!app.tree().contains("notes.md"));
    app.click("role:button \"New chat\"");
    app.frames(30);
    app.click("role:button \"Send message\"");
    app.frames(30);
    assert_eq!(calls.borrow()[0]["files"], json!([path]));
    assert_eq!(calls.borrow()[0]["text"], "");
    assert!(app.tree().contains("Upload failed"));
    assert!(app.tree().contains("notes.md"));
    assert_eq!(app.error(), None);
}

#[test]
fn native_composer_moves_with_navigation_and_preserves_unsent_text() {
    let (mut app, calls) = test_app();
    let editor = app.find("role:textbox").unwrap();
    let center = app.ui.scene.borrow().transformed_bounds(editor);
    assert!(center.y > 200. && center.y < 500., "{center:?}");
    app.fill("role:textbox", "unfinished");
    app.click("role:button \"Test chat\"");
    app.host.shared("t3.chat", Value::Nil).set(json_value(&json!({
        "id":"a","model":{"instanceId":"codex","model":"model"}
    })));
    app.frames(45);
    assert_eq!(app.error(), None);
    assert_eq!(app.find("role:textbox"), Some(editor));
    let dock = app.ui.scene.borrow().transformed_bounds(editor);
    assert!(dock.y > 600., "{dock:?}");
    app.fill("role:textbox", "hello");
    app.click("role:button \"Send message\"");
    app.frames(5);
    assert_eq!(
        &*calls.borrow(),
        &[json!({"op":"send","thread":"a","project":"p","text":"hello",
            "model":{"instanceId":"codex","model":"model"},"queue":false})]
    );
    let chat = app.host.shared("t3.chat", Value::Nil);
    chat.set(json_value(&json!({
        "id":"a","model":{"instanceId":"codex","model":"model"},"run":"run1",
        "approval":{"id":"req","title":"Approve command?","command":"echo test"}
    })));
    app.frames(30);
    app.click("role:button \"Deny\"");
    app.frames(5);
    assert_eq!(
        calls.borrow()[1],
        json!({"op":"respond","thread":"a","request":"req","accept":false})
    );
    chat.set(json_value(&json!({
        "id":"a","model":{"instanceId":"codex","model":"model"},"run":"run1"
    })));
    app.frames(30);
    app.fill("role:textbox", "follow up");
    app.click("role:button \"Queue message\"");
    app.frames(15);
    assert_eq!(calls.borrow()[2]["queue"], true);
    app.click("role:button \"Stop\"");
    app.frames(5);
    assert_eq!(calls.borrow()[3], json!({"op":"stop","thread":"a","run":"run1"}));
    app.click("role:button \"New chat\"");
    app.frames(45);
    assert_eq!(
        app.ui.editor_within(editor).unwrap().editor.borrow().text().as_ref(),
        "unfinished"
    );
    assert_eq!(app.error(), None);
}
