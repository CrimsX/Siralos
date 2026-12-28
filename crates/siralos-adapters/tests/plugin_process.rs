//! Process-level tests for the out-of-process plugin host.

#![cfg(feature = "plugin-test-fixture")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use siralos_adapters::plugin::load_plugins;
use siralos_adapters::provider::HostProvider;
use siralos_core::projection::segments::Stability;
use siralos_core::provider::{
    CancellationToken, ConversationItem, ModelEvent, ModelProvider,
    ModelRequest, ProviderEvent, ToolExecutionResult,
};
use siralos_core::tool::{PreToolUseDecision, PreToolUseHooks, Tool};

fn scratch() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "siralos-plugin-process-{}-{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn install_fixture(root: &Path, name: &str) -> PathBuf {
    let folder = root.join(name);
    fs::create_dir_all(&folder).unwrap();
    let command = if cfg!(windows) { "fixture.exe" } else { "fixture" };
    let destination = folder.join(command);
    fs::copy(env!("CARGO_BIN_EXE_siralos-plugin-fixture"), &destination)
        .expect("copy fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))
            .expect("executable bit");
    }
    fs::write(
        folder.join("module.toml"),
        format!("format = 1\nversion = \"0.1.0\"\ncommand = \"{command}\"\n"),
    )
    .unwrap();
    folder
}

fn tool_by_name<'a>(tools: &'a [Box<dyn Tool>], name: &str) -> &'a dyn Tool {
    tools
        .iter()
        .find(|tool| tool.definition().name == name)
        .map(|tool| tool.as_ref())
        .expect("tool present")
}

#[test]
fn real_module_process_initializes_lists_calls_fails_and_dies() {
    let root = scratch();
    let global_market = root.join("state").join("modules");
    let workspace = root.join("workspace");
    let local_market = workspace.join("modules");
    fs::create_dir_all(&global_market).unwrap();
    fs::create_dir_all(&local_market).unwrap();
    install_fixture(&global_market, "echo");
    install_fixture(&local_market, "localmod");

    let loaded =
        load_plugins(&global_market, &local_market, &[]).expect("global load");
    let names: Vec<String> =
        loaded.tools.iter().map(|tool| tool.definition().name).collect();
    assert_eq!(
        names,
        vec!["echo.die", "echo.echo", "echo.fail", "echo.service_count"]
    );
    assert!(loaded.report.contains(
        "echo 0.1.0 [global] tools: echo.die, echo.echo, echo.fail, echo.service_count; guidance: 1; context: 1; hooks: 1; services: 1; providers: 1; ui: 1; apps: 1; thing kinds: 1"
    ));
    assert_eq!(loaded.services.len(), 1);
    assert_eq!(loaded.services[0].module, "echo");
    assert_eq!(loaded.services[0].id, "ticker");
    assert_eq!(loaded.services[0].description, "Count service starts.");
    assert_eq!(loaded.providers.len(), 1);
    let provider = loaded.providers[0].clone();
    assert_eq!(provider.provider_id(), "echo-provider");
    assert_eq!(provider.models(), vec!["fixture-1"]);
    assert_eq!(loaded.guidance.len(), 1);
    assert_eq!(loaded.guidance[0].id, "siralos-project-plugin/echo/fixture");
    assert_eq!(loaded.guidance[0].title, "Plugin echo: Fixture guidance");
    assert_eq!(loaded.guidance[0].content, "Fixture module guidance.");
    assert_eq!(loaded.context.len(), 1);
    assert_eq!(loaded.context[0].id, "siralos-context-plugin/echo/state");
    assert_eq!(loaded.context[0].title, "Plugin echo: Fixture state");
    assert_eq!(loaded.context[0].stability, Stability::Contextual);
    assert_eq!(loaded.context[0].content, "Fixture contextual state.");
    assert_eq!(loaded.ui.len(), 1);
    assert_eq!(loaded.ui[0].id, "siralos-ui-plugin/echo/ready");
    assert_eq!(loaded.ui[0].module, "echo");
    assert_eq!(loaded.ui[0].text, "fixture echo ready");
    assert_eq!(loaded.apps.len(), 1);
    assert_eq!(loaded.apps[0].module, "echo");
    assert_eq!(loaded.apps[0].id, "fixture");
    assert_eq!(loaded.apps[0].description, "Fixture app.");
    assert_eq!(loaded.thing_kinds.len(), 1);
    assert_eq!(loaded.thing_kinds[0].module, "echo");
    assert_eq!(loaded.thing_kinds[0].id, "fixture-item");
    assert_eq!(loaded.thing_kinds[0].description, "A fixture thing.");
    assert!(loaded.report.contains(
        "localmod [local, disabled; enable with --enable-module localmod]"
    ));
    let token = CancellationToken::new();
    assert_eq!(
        loaded.hooks.decide("read", &json!({}), token.signal()),
        PreToolUseDecision::Allow
    );
    assert_eq!(
        loaded.hooks.decide("echo.echo", &json!({}), token.signal()),
        PreToolUseDecision::Ask
    );
    let host_provider = HostProvider::plugin(provider.clone());
    let model_request = ModelRequest {
        messages: vec![ConversationItem::UserMessage {
            content: "hello".to_owned(),
        }],
        tools: Vec::new(),
        system: None,
    };
    let events: Vec<ProviderEvent> =
        host_provider.stream(&model_request, token.signal()).collect();
    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        ProviderEvent::Event(ModelEvent::TextDelta { text })
            if text == "fixture provider replied to hello"
    ));
    assert!(matches!(&events[1], ProviderEvent::Event(ModelEvent::Completed)));
    let tool_request = ModelRequest {
        messages: vec![ConversationItem::UserMessage {
            content: "use-tool".to_owned(),
        }],
        tools: Vec::new(),
        system: None,
    };
    let events: Vec<ProviderEvent> =
        host_provider.stream(&tool_request, token.signal()).collect();
    assert!(matches!(
        &events[1],
        ProviderEvent::Event(ModelEvent::ToolCall {
            call_id,
            tool_name,
            ..
        }) if call_id == "c1" && tool_name == "read"
    ));
    let echo = tool_by_name(&loaded.tools, "echo.echo");
    let ToolExecutionResult::Success { output, summary } =
        echo.execute(&json!({"message": "hello"}), token.signal())
    else {
        panic!("echo failed");
    };
    assert_eq!(output["message"], "hello");
    assert_eq!(summary, "echoed");
    let service_count = tool_by_name(&loaded.tools, "echo.service_count");
    let ToolExecutionResult::Success { output, .. } =
        service_count.execute(&json!({}), token.signal())
    else {
        panic!("service count failed");
    };
    assert_eq!(output["started"], 1);
    let fail = tool_by_name(&loaded.tools, "echo.fail");
    match fail.execute(&json!({}), token.signal()) {
        ToolExecutionResult::Failed { message } => {
            assert!(
                message.contains("echo.fail: fixture tool failed"),
                "{message}"
            );
        }
        other => panic!("unexpected failure: {other:?}"),
    }
    let die = tool_by_name(&loaded.tools, "echo.die");
    match die.execute(&json!({}), token.signal()) {
        ToolExecutionResult::Failed { message } => {
            assert!(message.contains("process is unavailable"), "{message}");
        }
        other => panic!("unexpected death result: {other:?}"),
    }
    drop(loaded);

    let enabled =
        load_plugins(&global_market, &local_market, &["localmod".to_owned()])
            .expect("local load");
    assert_eq!(enabled.tools.len(), 8);
    assert_eq!(enabled.services.len(), 2);
    assert_eq!(enabled.providers.len(), 2);
    assert!(
        enabled
            .providers
            .iter()
            .any(|provider| provider.provider_id() == "localmod-provider")
    );
    assert!(enabled.services.iter().any(|service| {
        service.module == "localmod" && service.id == "ticker"
    }));
    assert_eq!(enabled.guidance.len(), 2);
    assert_eq!(enabled.context.len(), 2);
    assert_eq!(enabled.ui.len(), 2);
    assert!(enabled.ui.iter().any(|notice| {
        notice.id == "siralos-ui-plugin/localmod/ready"
            && notice.text == "fixture localmod ready"
    }));
    assert!(enabled.context.iter().any(|segment| {
        segment.id == "siralos-context-plugin/localmod/state"
    }));
    assert_eq!(
        enabled.hooks.decide("read", &json!({}), token.signal()),
        PreToolUseDecision::Allow
    );
    assert_eq!(enabled.apps.len(), 2);
    assert!(
        enabled
            .apps
            .iter()
            .any(|app| app.module == "localmod" && app.id == "fixture")
    );
    assert_eq!(enabled.thing_kinds.len(), 2);
    assert!(enabled.thing_kinds.iter().any(|kind| {
        kind.module == "localmod" && kind.id == "fixture-item"
    }));
    assert!(enabled.guidance.iter().any(|segment| {
        segment.id == "siralos-project-plugin/localmod/fixture"
    }));
    assert!(enabled.report.contains("localmod 0.1.0 [local, enabled] tools: localmod.die, localmod.echo, localmod.fail, localmod.service_count; guidance: 1; context: 1; hooks: 1; services: 1; providers: 1; ui: 1; apps: 1; thing kinds: 1"));
    let local_echo = tool_by_name(&enabled.tools, "localmod.echo");
    let ToolExecutionResult::Success { output, .. } =
        local_echo.execute(&json!({"local": true}), token.signal())
    else {
        panic!("local echo failed");
    };
    assert_eq!(output["local"], true);
    drop(enabled);
    let _ = fs::remove_dir_all(root);
}
