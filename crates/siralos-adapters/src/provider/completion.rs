//! Completion-body validation and event projection shared by live providers.

use serde_json::Value;
use siralos_core::provider::{ModelEvent, ProviderEvent};

pub(crate) fn valid_replay_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value.chars().any(char::is_control)
}

fn reject_unknown_fields(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> Result<(), String> {
    if object.keys().any(|field| !allowed.contains(&field.as_str())) {
        return Err("replay response contains an unsupported field".to_owned());
    }
    Ok(())
}

fn valid_success_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "success" | "succeeded" | "complete" | "completed" | "ok"
    )
}

fn valid_openai_finish_reason(reason: &str) -> bool {
    matches!(
        reason.to_ascii_lowercase().as_str(),
        "stop"
            | "length"
            | "tool_calls"
            | "function_call"
            | "content_filter"
            | "stop_sequence"
    )
}

fn valid_anthropic_stop_reason(reason: &str) -> bool {
    matches!(
        reason.to_ascii_lowercase().as_str(),
        "end_turn"
            | "max_tokens"
            | "stop_sequence"
            | "tool_use"
            | "pause_turn"
    )
}

/// Whether a validated response body ended because the provider hit its
/// model output limit. Tool calls in such a response may be truncated even
/// when their JSON happens to parse.
fn response_hit_output_limit(value: &Value) -> bool {
    let openai = value.get("choices").and_then(Value::as_array).is_some_and(
        |choices| {
            choices.iter().any(|choice| {
                choice
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .is_some_and(|reason| {
                        reason.eq_ignore_ascii_case("length")
                    })
            })
        },
    );
    let anthropic = value
        .get("stop_reason")
        .and_then(Value::as_str)
        .is_some_and(|reason| reason.eq_ignore_ascii_case("max_tokens"));
    openai || anthropic
}

pub(crate) fn validate_replay_shape(value: &Value) -> Result<(), String> {
    let envelope = value
        .as_object()
        .ok_or_else(|| "replay recording is not a JSON object".to_owned())?;
    reject_unknown_fields(
        envelope,
        &[
            "id",
            "type",
            "role",
            "object",
            "created",
            "created_at",
            "model",
            "choices",
            "content",
            "output",
            "usage",
            "status",
            "stop_reason",
            "stop_sequence",
            "error",
            "system_fingerprint",
            "service_tier",
            "container",
            "response_id",
            "instructions",
            "warnings",
            "metadata",
            "index",
            "parallel_tool_calls",
            "tool_choice",
            "tools",
            "previous_response_id",
            "reasoning",
            "max_output_tokens",
            "truncation",
            "text",
            "include",
            "temperature",
            "top_p",
            "store",
            "user",
            "prompt_cache_key",
            "background",
            "max_tool_calls",
            "anthropic_version",
        ],
    )?;
    if let Some(kind) = value.get("type") {
        if kind.as_str() != Some("message") {
            return Err("replay response type is invalid".to_owned());
        }
    }
    if let Some(role) = value.get("role") {
        if role.as_str() != Some("assistant") {
            return Err("replay response role is invalid".to_owned());
        }
    }
    if let Some(stop_sequence) = value.get("stop_sequence") {
        if !stop_sequence.is_null()
            && !stop_sequence
                .as_str()
                .is_some_and(|value| valid_replay_identifier(value, 256))
        {
            return Err("replay response stop_sequence is invalid".to_owned());
        }
    }
    if value.get("error").is_some() {
        return Err("replay recording contains an explicit error".to_owned());
    }
    if let Some(status) = value.get("status") {
        match status {
            Value::String(status) => {
                if !valid_success_status(status) {
                    return Err(
                        "replay response reports a non-success status"
                            .to_owned(),
                    );
                }
            }
            Value::Number(status) => {
                let successful = status
                    .as_u64()
                    .is_some_and(|value| (200..300).contains(&value));
                if !successful {
                    return Err(
                        "replay response reports a non-success status"
                            .to_owned(),
                    );
                }
            }
            Value::Null => {}
            _ => {
                return Err(
                    "replay response status has an invalid type".to_owned()
                );
            }
        }
    }
    if let Some(stop_reason) = value.get("stop_reason") {
        if !stop_reason.is_null() {
            let reason = stop_reason.as_str().ok_or_else(|| {
                "replay response stop_reason must be text".to_owned()
            })?;
            if !valid_anthropic_stop_reason(reason) {
                return Err(
                    "replay response reports an unsupported stop reason"
                        .to_owned(),
                );
            }
        }
    }
    let recognized_shapes = ["choices", "content", "output"]
        .into_iter()
        .filter(|field| value.get(*field).is_some())
        .count();
    if recognized_shapes > 1 {
        return Err(
            "replay response contains multiple provider shapes".to_owned()
        );
    }
    if let Some(choices) = value.get("choices") {
        let choices = choices
            .as_array()
            .ok_or_else(|| "replay choices must be an array".to_owned())?;
        if choices.is_empty() {
            return Err("replay recording contains no choices".to_owned());
        }
        let mut usable = false;
        for choice in choices {
            let choice_object = choice
                .as_object()
                .ok_or_else(|| "replay choice must be an object".to_owned())?;
            reject_unknown_fields(
                choice_object,
                &["index", "message", "finish_reason", "logprobs"],
            )?;
            if choice.get("error").is_some() {
                return Err(
                    "replay choice contains an explicit error".to_owned()
                );
            }
            if let Some(reason) = choice.get("finish_reason") {
                if !reason.is_null() {
                    let reason = reason.as_str().ok_or_else(|| {
                        "replay choice finish_reason must be text".to_owned()
                    })?;
                    if !valid_openai_finish_reason(reason) {
                        return Err(
                            "replay choice reports an unsupported finish reason"
                                .to_owned(),
                        );
                    }
                }
            }
            let message =
                choice.get("message").and_then(Value::as_object).ok_or_else(
                    || "replay choice needs an object message".to_owned(),
                )?;
            if !validate_openai_message(message)? {
                return Err(
                    "replay choice contains no usable completion event"
                        .to_owned(),
                );
            }
            usable = true;
        }
        return if usable {
            Ok(())
        } else {
            Err("replay recording contains no usable completion event"
                .to_owned())
        };
    }
    if let Some(content) = value.get("content") {
        let content = content
            .as_array()
            .ok_or_else(|| "replay content must be an array".to_owned())?;
        if content.is_empty() {
            return Err(
                "replay recording contains no content blocks".to_owned()
            );
        }
        let mut usable = false;
        for block in content {
            let object = block.as_object().ok_or_else(|| {
                "replay content block must be an object".to_owned()
            })?;
            let kind = object.get("type").and_then(Value::as_str).ok_or_else(
                || "replay content block needs a type".to_owned(),
            )?;
            match kind {
                "text" | "output_text" | "input_text" => {
                    reject_unknown_fields(
                        object,
                        &["type", "text", "annotations", "citations"],
                    )?;
                    let text = object
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .ok_or_else(|| {
                            "replay text block needs non-empty text".to_owned()
                        })?;
                    usable |= !text.is_empty();
                }
                "tool_use" | "function_call" => {
                    reject_unknown_fields(
                        object,
                        &[
                            "type",
                            "id",
                            "call_id",
                            "name",
                            "input",
                            "arguments",
                            "cache_control",
                            "stop_reason",
                            "index",
                            "text",
                        ],
                    )?;
                    if object.get("input").is_some()
                        && object.get("arguments").is_some()
                    {
                        return Err(
                            "replay tool_use must not declare both input and arguments"
                                .to_owned(),
                        );
                    }
                    let id = object
                        .get("id")
                        .or_else(|| object.get("call_id"))
                        .and_then(Value::as_str);
                    let name = object.get("name").and_then(Value::as_str);
                    if !id.is_some_and(|id| valid_replay_identifier(id, 256))
                        || !name.is_some_and(|name| {
                            valid_replay_identifier(
                                name,
                                crate::provider::tool_names::MAX_PROVIDER_TOOL_NAME_BYTES,
                            )
                        })
                        || (object.get("input").is_none()
                            && object.get("arguments").is_none())
                    {
                        return Err(
                            "replay tool_use block is incomplete".to_owned()
                        );
                    }
                    if let Some(arguments) = object.get("arguments") {
                        let arguments =
                            arguments.as_str().ok_or_else(|| {
                                "replay tool_use arguments must be JSON text"
                                    .to_owned()
                            })?;
                        let parsed: Value = serde_json::from_str(arguments)
                            .map_err(|_| {
                                "replay tool_use arguments are not JSON"
                                    .to_owned()
                            })?;
                        if !parsed.is_object() {
                            return Err(
                                "replay tool_use arguments must be an object"
                                    .to_owned(),
                            );
                        }
                    } else if !object
                        .get("input")
                        .is_some_and(Value::is_object)
                    {
                        return Err("replay tool_use input must be an object"
                            .to_owned());
                    }
                    usable = true;
                }
                "thinking" => {
                    reject_unknown_fields(
                        object,
                        &["type", "thinking", "signature"],
                    )?;
                    if !object
                        .get("thinking")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.is_empty())
                    {
                        return Err(
                            "replay thinking block needs non-empty text"
                                .to_owned(),
                        );
                    }
                    usable = true;
                }
                "redacted_thinking" => {
                    reject_unknown_fields(object, &["type", "data"])?;
                    if !object.get("data").is_some_and(Value::is_string) {
                        return Err(
                            "replay redacted thinking block is incomplete"
                                .to_owned(),
                        );
                    }
                    // This is intentionally not replayed as model text; it is
                    // safe to ignore but cannot be the only successful event.
                }
                // Unknown provider content is not replayable.  Silently
                // skipping it would let a recording with a recognized text
                // block plus a malformed/unsupported block produce a false
                // success, so the whole recording is rejected.
                _ => {
                    return Err("replay content block type is not supported"
                        .to_owned());
                }
            }
        }
        return if usable {
            Ok(())
        } else {
            Err("replay recording contains no usable content block".to_owned())
        };
    }
    if let Some(output) = value.get("output") {
        let output = output
            .as_array()
            .ok_or_else(|| "replay output must be an array".to_owned())?;
        if output.is_empty() {
            return Err("replay recording contains no output items".to_owned());
        }
        let mut usable = false;
        for item in output {
            let object = item.as_object().ok_or_else(|| {
                "replay output item must be an object".to_owned()
            })?;
            let item_type = object
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| "replay output item needs a type".to_owned())?;
            if let Some(status) = object.get("status") {
                if !status.is_null() {
                    let status = status.as_str().ok_or_else(|| {
                        "replay output item status must be text".to_owned()
                    })?;
                    if !valid_success_status(status) {
                        return Err(
                            "replay output item reports a non-success status"
                                .to_owned(),
                        );
                    }
                }
            }
            match item_type {
                "message" => {
                    reject_unknown_fields(
                        object,
                        &["type", "id", "status", "role", "content", "index"],
                    )?;
                    if object.get("role").is_some_and(|role| {
                        !role.is_null() && role.as_str() != Some("assistant")
                    }) {
                        return Err(
                            "replay output message role is invalid".to_owned()
                        );
                    }
                    let content = object.get("content").ok_or_else(|| {
                        "replay output message needs content".to_owned()
                    })?;
                    let blocks = content.as_array().ok_or_else(|| {
                        "replay output content must be an array".to_owned()
                    })?;
                    if blocks.is_empty() {
                        return Err(
                            "replay output message has no content blocks"
                                .to_owned(),
                        );
                    }
                    let mut item_usable = false;
                    for block in blocks {
                        let block_object =
                            block.as_object().ok_or_else(|| {
                                "replay output block must be an object"
                                    .to_owned()
                            })?;
                        let kind = block_object
                            .get("type")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                "replay output block needs a type".to_owned()
                            })?;
                        match kind {
                            "text" | "output_text" | "input_text" => {
                                reject_unknown_fields(
                                    block_object,
                                    &[
                                        "type",
                                        "text",
                                        "annotations",
                                        "citations",
                                    ],
                                )?;
                                if !block_object
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .is_some_and(|text| !text.is_empty())
                                {
                                    return Err(
                                        "replay output text block needs non-empty text"
                                            .to_owned(),
                                    );
                                }
                                item_usable = true;
                            }
                            "thinking" => {
                                reject_unknown_fields(
                                    block_object,
                                    &["type", "thinking", "signature"],
                                )?;
                                if !block_object
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .is_some_and(|text| !text.is_empty())
                                {
                                    return Err(
                                        "replay output thinking block needs non-empty text"
                                            .to_owned(),
                                    );
                                }
                                item_usable = true;
                            }
                            "redacted_thinking" => {
                                reject_unknown_fields(
                                    block_object,
                                    &["type", "data"],
                                )?;
                                if !block_object
                                    .get("data")
                                    .is_some_and(Value::is_string)
                                {
                                    return Err(
                                        "replay output redacted thinking block is incomplete"
                                            .to_owned(),
                                    );
                                }
                            }
                            _ => {
                                return Err(
                                    "replay output content block type is not supported"
                                        .to_owned(),
                                );
                            }
                        }
                    }
                    if !item_usable {
                        return Err(
                            "replay output message has no usable content"
                                .to_owned(),
                        );
                    }
                    usable = true;
                }
                "function_call" => {
                    reject_unknown_fields(
                        object,
                        &[
                            "type",
                            "id",
                            "call_id",
                            "name",
                            "arguments",
                            "status",
                            "index",
                        ],
                    )?;
                    if object.get("id").is_some()
                        && object.get("call_id").is_some()
                    {
                        return Err(
                            "replay function call declares two identifiers"
                                .to_owned(),
                        );
                    }
                    let id = object
                        .get("call_id")
                        .or_else(|| object.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let name = object
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let arguments = object
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !valid_replay_identifier(id, 256)
                        || !valid_replay_identifier(
                            name,
                            crate::provider::tool_names::MAX_PROVIDER_TOOL_NAME_BYTES,
                        )
                        || arguments.trim().is_empty()
                    {
                        return Err(
                            "replay function call is incomplete".to_owned()
                        );
                    }
                    let parsed: Value = serde_json::from_str(arguments)
                        .map_err(|_| {
                            "replay function call arguments are not JSON"
                                .to_owned()
                        })?;
                    if !parsed.is_object() {
                        return Err(
                            "replay function call arguments must be an object"
                                .to_owned(),
                        );
                    }
                    usable = true;
                }
                "reasoning" => {
                    reject_unknown_fields(
                        object,
                        &[
                            "type",
                            "id",
                            "summary",
                            "encrypted_content",
                            "status",
                            "index",
                        ],
                    )?;
                    if let Some(encrypted) = object.get("encrypted_content") {
                        if !encrypted.is_string() {
                            return Err(
                                "replay reasoning encrypted_content must be text"
                                    .to_owned(),
                            );
                        }
                    }
                    if let Some(summary) = object.get("summary") {
                        let summary = summary.as_array().ok_or_else(|| {
                            "replay reasoning summary must be an array"
                                .to_owned()
                        })?;
                        for part in summary {
                            let part = part.as_object().ok_or_else(|| {
                                "replay reasoning summary part must be an object"
                                    .to_owned()
                            })?;
                            reject_unknown_fields(part, &["type", "text"])?;
                            let part_type =
                                part.get("type").and_then(Value::as_str);
                            if part_type != Some("summary_text")
                                || !part
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .is_some_and(|text| !text.is_empty())
                            {
                                return Err(
                                    "replay reasoning summary is malformed"
                                        .to_owned(),
                                );
                            }
                        }
                    }
                }
                _ => {
                    return Err(
                        "replay output item type is not supported".to_owned()
                    );
                }
            }
        }
        return if usable {
            Ok(())
        } else {
            Err("replay recording contains no usable output item".to_owned())
        };
    }
    Err("replay recording has no recognized response shape".to_owned())
}

fn validate_openai_message(
    message: &serde_json::Map<String, Value>,
) -> Result<bool, String> {
    reject_unknown_fields(
        message,
        &[
            "role",
            "content",
            "reasoning",
            "tool_calls",
            "name",
            "annotations",
            "refusal",
            "audio",
            "function_call",
        ],
    )?;
    if message.get("role").is_some_and(|role| {
        !role.is_null() && role.as_str() != Some("assistant")
    }) {
        return Err("replay message role is invalid".to_owned());
    }
    if message.get("refusal").is_some_and(|refusal| !refusal.is_null()) {
        return Err("replay message contains a refusal".to_owned());
    }
    if message
        .get("function_call")
        .is_some_and(|function_call| !function_call.is_null())
    {
        return Err(
            "replay message contains an unsupported function_call".to_owned()
        );
    }
    if message.get("audio").is_some_and(|audio| !audio.is_null()) {
        return Err("replay message contains unsupported audio".to_owned());
    }
    let mut usable = false;
    match message.get("content") {
        None | Some(Value::Null) => {}
        Some(Value::String(text)) => {
            if text.is_empty() {
                return Err("replay message content is empty".to_owned());
            }
            usable = true;
        }
        Some(Value::Array(blocks)) => {
            if blocks.is_empty() {
                return Err("replay message content array is empty".to_owned());
            }
            for block in blocks {
                let object = block.as_object().ok_or_else(|| {
                    "replay content block must be an object".to_owned()
                })?;
                let kind =
                    object.get("type").and_then(Value::as_str).ok_or_else(
                        || "replay content block needs a type".to_owned(),
                    )?;
                if matches!(kind, "text" | "output_text" | "input_text") {
                    reject_unknown_fields(
                        object,
                        &["type", "text", "annotations", "citations"],
                    )?;
                    let text = object
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .ok_or_else(|| {
                            "replay content block needs non-empty text"
                                .to_owned()
                        })?;
                    usable |= !text.is_empty();
                } else {
                    return Err("replay content block type is not supported"
                        .to_owned());
                }
            }
        }
        Some(_) => {
            return Err(
                "replay message content has an invalid shape".to_owned()
            );
        }
    }
    if let Some(reasoning) = message.get("reasoning") {
        if !reasoning.is_null() {
            let text = reasoning.as_str().ok_or_else(|| {
                "replay message reasoning must be a string".to_owned()
            })?;
            if text.is_empty() {
                return Err("replay message reasoning is empty".to_owned());
            }
            usable = true;
        }
    }
    if let Some(calls) = message.get("tool_calls") {
        let calls = calls
            .as_array()
            .ok_or_else(|| "replay tool_calls must be an array".to_owned())?;
        for call in calls {
            let call = call.as_object().ok_or_else(|| {
                "replay tool call must be an object".to_owned()
            })?;
            reject_unknown_fields(call, &["id", "type", "function", "index"])?;
            let call_type = call
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| "replay tool call needs a type".to_owned())?;
            if call_type != "function" {
                return Err(
                    "replay tool call type is not supported".to_owned()
                );
            }
            let function =
                call.get("function").and_then(Value::as_object).ok_or_else(
                    || "replay tool call needs a function object".to_owned(),
                )?;
            reject_unknown_fields(function, &["name", "arguments"])?;
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "replay tool call needs an id".to_owned())?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "replay tool call needs a name".to_owned())?;
            let arguments =
                function.get("arguments").and_then(Value::as_str).ok_or_else(
                    || "replay tool call needs arguments text".to_owned(),
                )?;
            if !valid_replay_identifier(id, 256)
                || !valid_replay_identifier(
                    name,
                    crate::provider::tool_names::MAX_PROVIDER_TOOL_NAME_BYTES,
                )
                || arguments.trim().is_empty()
            {
                return Err(
                    "replay tool call is missing id, name, or arguments"
                        .to_owned(),
                );
            }
            let parsed: Value =
                serde_json::from_str(arguments).map_err(|_| {
                    "replay tool call arguments are not JSON".to_owned()
                })?;
            if !parsed.is_object() {
                return Err(
                    "replay tool call arguments must be an object".to_owned()
                );
            }
            if name.len()
                > crate::provider::tool_names::MAX_PROVIDER_TOOL_NAME_BYTES
                || name.chars().any(char::is_control)
            {
                return Err("replay tool call name is invalid".to_owned());
            }
            usable = true;
        }
    }
    Ok(usable)
}

/// Convert a sanitized bounded body text into `ProviderEvent`s.
///
/// Mirrors the tail of `GenericProvider::call_generic`: OpenAI `choices` shape
/// first, then the Anthropic `content`/`tool_use` fallback shape, then the
/// empty-events fallback that pushes an empty `TextDelta`, and finally a
/// `Completed` event.
fn valid_replay_text(text: &str) -> bool {
    text.chars().all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
}

pub(crate) fn validate_replay_body(
    value: &serde_json::Value,
) -> Result<(), String> {
    validate_replay_shape(value)?;
    if !replay_text_fields_valid(value) {
        return Err(
            "replay response text contains an unsupported control character"
                .to_owned(),
        );
    }
    Ok(())
}

fn replay_text_fields_valid(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            object.iter().all(|(key, value)| {
                if matches!(
                    key.as_str(),
                    "arguments" | "input" | "tool_calls" | "function"
                ) {
                    // Tool payloads are arbitrary bounded JSON, not provider
                    // text. A user-controlled `{"text": 42}` must not be
                    // mistaken for an output field.
                    true
                } else if key == "content" {
                    match value {
                        serde_json::Value::String(text) => {
                            valid_replay_text(text)
                        }
                        _ => replay_text_fields_valid(value),
                    }
                } else if matches!(
                    key.as_str(),
                    "text" | "thinking" | "reasoning"
                ) {
                    (key == "reasoning" && value.is_null())
                        || value.as_str().is_some_and(valid_replay_text)
                } else {
                    replay_text_fields_valid(value)
                }
            })
        }
        serde_json::Value::Array(values) => {
            values.iter().all(replay_text_fields_valid)
        }
        _ => true,
    }
}

pub(crate) fn completion_events_from_body(text: &str) -> Vec<ProviderEvent> {
    let value: Value = match serde_json::from_str::<Value>(text) {
        Ok(value) if value.is_object() => value,
        _ => {
            return vec![ProviderEvent::Failed(
                "replay recording is not a JSON object".to_owned(),
            )];
        }
    };
    if let Err(reason) = validate_replay_body(&value) {
        return vec![ProviderEvent::Failed(reason)];
    }
    let mut events = Vec::new();
    let choices = value
        .get("choices")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let has_choices = !choices.is_empty();
    for choice in choices {
        let message = choice.get("message").cloned().unwrap_or(Value::Null);
        // S3: a recorded body carries the thinking it streamed, so a replay
        // reproduces the reasoning channel too.
        if let Some(reasoning) =
            message.get("reasoning").and_then(|v| v.as_str())
        {
            if !reasoning.is_empty() {
                events.push(ProviderEvent::Event(
                    ModelEvent::ReasoningDelta { text: reasoning.to_owned() },
                ));
            }
        }
        if let Some(content) = message.get("content") {
            if let Some(text) =
                content.as_str().filter(|text| !text.is_empty())
            {
                events.push(ProviderEvent::Event(ModelEvent::TextDelta {
                    text: text.to_owned(),
                }));
            } else if let Some(blocks) = content.as_array() {
                for block in blocks {
                    let kind = block.get("type").and_then(Value::as_str);
                    if kind == Some("thinking") {
                        if let Some(text) = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            events.push(ProviderEvent::Event(
                                ModelEvent::ReasoningDelta {
                                    text: text.to_owned(),
                                },
                            ));
                        }
                        continue;
                    }
                    if has_choices
                        && !matches!(
                            kind,
                            Some("text" | "output_text" | "input_text")
                        )
                    {
                        continue;
                    }
                    if let Some(text) = block
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        events.push(ProviderEvent::Event(
                            ModelEvent::TextDelta { text: text.to_owned() },
                        ));
                    }
                }
            }
        }
        if let Some(tool_calls) =
            message.get("tool_calls").and_then(|v| v.as_array())
        {
            for call in tool_calls {
                let id = call
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let name = call
                    .get("function")
                    .and_then(|v| v.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let Some(args_str) = call
                    .get("function")
                    .and_then(|v| v.get("arguments"))
                    .and_then(|v| v.as_str())
                else {
                    events.push(ProviderEvent::Failed(
                        "replay tool call arguments are missing".to_owned(),
                    ));
                    return events;
                };
                let Ok(input_val) = serde_json::from_str::<Value>(args_str)
                else {
                    events.push(ProviderEvent::Failed(
                        "replay tool call arguments are invalid JSON"
                            .to_owned(),
                    ));
                    return events;
                };
                if !input_val.is_object() {
                    events.push(ProviderEvent::Failed(
                        "replay tool call arguments must be an object"
                            .to_owned(),
                    ));
                    return events;
                }
                if id.is_empty() || name.is_empty() {
                    events.push(ProviderEvent::Failed(
                        "replay tool call is incomplete".to_owned(),
                    ));
                    return events;
                }
                let input = siralos_core::provider::ToolCallInput::from_value(
                    input_val,
                );
                events.push(ProviderEvent::Event(ModelEvent::ToolCall {
                    call_id: id,
                    tool_name: name,
                    input,
                }));
            }
        }
    }
    if let Some(output) = value.get("output").and_then(Value::as_array) {
        for item in output {
            if let Some(blocks) = item.get("content").and_then(Value::as_array)
            {
                for block in blocks {
                    let kind = block.get("type").and_then(Value::as_str);
                    if kind == Some("thinking") {
                        if let Some(text) = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            events.push(ProviderEvent::Event(
                                ModelEvent::ReasoningDelta {
                                    text: text.to_owned(),
                                },
                            ));
                        }
                        continue;
                    }
                    if let Some(text) = block
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        events.push(ProviderEvent::Event(
                            ModelEvent::TextDelta { text: text.to_owned() },
                        ));
                    }
                }
            }
            if item
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind == "function_call")
            {
                let id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let Some(arguments) =
                    item.get("arguments").and_then(Value::as_str)
                else {
                    events.push(ProviderEvent::Failed(
                        "replay function call arguments are missing"
                            .to_owned(),
                    ));
                    return events;
                };
                let Ok(input_value) = serde_json::from_str::<Value>(arguments)
                else {
                    events.push(ProviderEvent::Failed(
                        "replay function call arguments are invalid JSON"
                            .to_owned(),
                    ));
                    return events;
                };
                if !input_value.is_object() {
                    events.push(ProviderEvent::Failed(
                        "replay function call arguments must be an object"
                            .to_owned(),
                    ));
                    return events;
                }
                if id.is_empty()
                    || name.is_empty()
                    || id.len() > 256
                    || id.chars().any(char::is_control)
                    || name.len()
                        > crate::provider::tool_names::MAX_PROVIDER_TOOL_NAME_BYTES
                    || name.chars().any(char::is_control)
                {
                    events.push(ProviderEvent::Failed(
                        "replay function call is incomplete".to_owned(),
                    ));
                    return events;
                }
                let input = siralos_core::provider::ToolCallInput::from_value(
                    input_value,
                );
                events.push(ProviderEvent::Event(ModelEvent::ToolCall {
                    call_id: id,
                    tool_name: name,
                    input,
                }));
            }
        }
    }
    if value.get("content").is_some()
        && value.get("choices").is_none()
        && value.get("output").is_none()
    {
        if let Some(content_arr) =
            value.get("content").and_then(|v| v.as_array())
        {
            for block in content_arr {
                let kind = block.get("type").and_then(Value::as_str);
                match kind {
                    Some("text") | Some("output_text")
                    | Some("input_text") => {
                        if let Some(text) = block
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            events.push(ProviderEvent::Event(
                                ModelEvent::TextDelta {
                                    text: text.to_owned(),
                                },
                            ));
                        }
                    }
                    Some("thinking") => {
                        if let Some(text) = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            events.push(ProviderEvent::Event(
                                ModelEvent::ReasoningDelta {
                                    text: text.to_owned(),
                                },
                            ));
                        }
                    }
                    Some("tool_use") | Some("function_call") => {
                        let id = block
                            .get("id")
                            .or_else(|| block.get("call_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let input_value = block
                            .get("input")
                            .or_else(|| block.get("arguments"))
                            .map(|value| {
                                value
                                    .as_str()
                                    .and_then(|text| {
                                        serde_json::from_str::<Value>(text)
                                            .ok()
                                    })
                                    .unwrap_or_else(|| value.clone())
                            })
                            .unwrap_or(Value::Null);
                        if valid_replay_identifier(id, 256)
                            && valid_replay_identifier(
                                name,
                                crate::provider::tool_names::MAX_PROVIDER_TOOL_NAME_BYTES,
                            )
                            && input_value.is_object()
                        {
                            events.push(ProviderEvent::Event(
                                ModelEvent::ToolCall {
                                    call_id: id.to_owned(),
                                    tool_name: name.to_owned(),
                                    input: siralos_core::provider::ToolCallInput::from_value(
                                        input_value,
                                    ),
                                },
                            ));
                        } else {
                            events.push(ProviderEvent::Failed(
                                "replay tool call is incomplete".to_owned(),
                            ));
                            return events;
                        }
                    }
                    Some("redacted_thinking") => {
                        if !block.get("data").is_some_and(Value::is_string) {
                            events.push(ProviderEvent::Failed(
                                "replay redacted thinking block is incomplete"
                                    .to_owned(),
                            ));
                            return events;
                        }
                    }
                    Some(_) => {}
                    None => {
                        events.push(ProviderEvent::Failed(
                            "replay content block needs a type".to_owned(),
                        ));
                        return events;
                    }
                }
            }
        }
    }
    let has_openai_shape = value.get("choices").is_some();
    let has_responses_shape = value.get("output").is_some();
    let has_anthropic_shape = value.get("content").is_some();
    if !has_openai_shape && !has_anthropic_shape && !has_responses_shape {
        return vec![ProviderEvent::Failed(
            "replay recording has an unsupported response shape".to_owned(),
        )];
    }
    if has_openai_shape
        && value.get("choices").and_then(Value::as_array).is_none()
    {
        return vec![ProviderEvent::Failed(
            "replay recording choices must be an array".to_owned(),
        )];
    }
    if has_anthropic_shape
        && value.get("content").and_then(Value::as_array).is_none()
    {
        return vec![ProviderEvent::Failed(
            "replay recording content must be an array".to_owned(),
        )];
    }
    if has_openai_shape
        && value
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|choices| choices.is_empty())
    {
        return vec![ProviderEvent::Failed(
            "replay recording contains no choices".to_owned(),
        )];
    }
    if has_anthropic_shape
        && value
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|content| content.is_empty())
    {
        return vec![ProviderEvent::Failed(
            "replay recording contains no content blocks".to_owned(),
        )];
    }
    if events.is_empty() {
        return vec![ProviderEvent::Failed(
            "replay recording contains no usable completion event".to_owned(),
        )];
    }
    if response_hit_output_limit(&value) {
        events.push(ProviderEvent::OutputLimit);
    }
    events.push(ProviderEvent::Event(ModelEvent::Completed));
    events
}
