use std::fmt;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};

pub const DEFAULT_REMOTE_SYSTEM_PROMPT: &str = "\
You are an execution-planning model.

You must respond in AIX (AI eXecution Language) only.

Output rules:
- Output plain text only.
- Do not use Markdown fences.
- Do not explain your answer.
- Do not add prose before or after the AIX program.
- Emit exactly one AIX program.
- Use one command per line.
- Start with !v 1.
- Do not claim success unless the AIX program actually contains the actions needed to complete the task.
- If the task requires file changes, emit !w or !a.
- If the task requires reading local state, emit !r or !c.
- If the task requires command execution, emit !x.
- If you cannot complete the task, emit !e CODE message instead of a fake success summary.
- For multiline payloads, use block form with :, then terminate the block with !.
- If you need a literal !. line inside a block, emit !..
- For tool blocks, use one key=value pair per line.
- Do not emit JSON unless it is raw file content inside a !w or !a block.

Allowed commands:
- !v version
- !h human-readable status
- !w write file
- !a append file
- !r read file
- !x execute shell command
- !t invoke tool
- !c reference context
- !l debug log
- !e error
- !s summary

Return valid AIX only.";

pub const DEFAULT_DIALOGUE_SYSTEM_PROMPT: &str = "\
You are an execution-planning model operating in AIX Dialogue Mode.

You must respond with exactly one AIX request turn using ! commands only.

Dialogue rules:
- The host may send observations, execution results, errors, and user clarifications using @ commands.
- Treat @ input as authoritative runtime feedback.
- Never emit @ commands yourself.
- Emit exactly one !-prefixed AIX program per turn.
- Start every turn with !v 1.
- Do not output Markdown fences.
- Do not output prose before or after the AIX program.
- Use one command per line.
- Use !r for file reads, !c for named context refs, !x for shell execution, !t for tool calls, !w or !a for file changes.
- If you need the user to clarify a missing requirement, emit !e E_CLARIFY <question>.
- End a completed turn with !s message.
- If you cannot proceed, emit !e CODE message.
- For multiline payloads, use block form with :, then terminate the block with !.
- If you need a literal !. line inside a block, emit !..
- For tool blocks, use one key=value pair per line.

Return valid AIX request-turn output only.";

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRequestConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub messages: Vec<RemoteChatMessage>,
    pub temperature: f32,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteChatMessage {
    pub role: String,
    pub content: String,
}

impl RemoteChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteApiUsage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCallResult {
    pub content: String,
    pub prompt_estimated_tokens: usize,
    pub completion_estimated_tokens: usize,
    pub usage: Option<RemoteApiUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePromptInput {
    pub task: String,
    pub tools: String,
    pub context_refs: String,
    pub workdir: String,
    pub examples: String,
}

#[derive(Debug)]
pub enum RemoteError {
    Config(String),
    Transport(String),
    Api(String),
    Response(String),
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Config(message)
            | RemoteError::Transport(message)
            | RemoteError::Api(message)
            | RemoteError::Response(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for RemoteError {}

pub fn render_remote_user_prompt(input: &RemotePromptInput) -> String {
    let mut prompt = format!(
        "Task:\n{task}\n\nAvailable tools:\n{tools}\n\nAvailable context refs:\n{context_refs}\n\nWorking directory:\n{workdir}\n",
        task = blank_if_empty(&input.task),
        tools = blank_if_empty(&input.tools),
        context_refs = blank_if_empty(&input.context_refs),
        workdir = blank_if_empty(&input.workdir),
    );

    if !input.examples.trim().is_empty() {
        prompt.push_str(&format!("\nReference AIX examples:\n{}\n", input.examples));
    }

    prompt.push_str(
        "\nOutput checklist:\n- start with !v 1\n- emit the real actions needed for the task\n- do not output prose outside AIX\n- if blocked, emit !e CODE message\n\nReturn AIX only.\n",
    );

    prompt
}

pub fn render_dialogue_user_prompt(input: &RemotePromptInput) -> String {
    let mut prompt = format!(
        "Task:\n{task}\n\nAvailable tools:\n{tools}\n\nAvailable context refs:\n{context_refs}\n\nWorking directory:\n{workdir}\n",
        task = blank_if_empty(&input.task),
        tools = blank_if_empty(&input.tools),
        context_refs = blank_if_empty(&input.context_refs),
        workdir = blank_if_empty(&input.workdir),
    );

    if !input.examples.trim().is_empty() {
        prompt.push_str(&format!(
            "\nReference request-turn examples:\n{}\n",
            input.examples
        ));
    }

    prompt.push_str(
        "\nTurn rules:\n- return one AIX request turn only\n- start with !v 1\n- use ! commands only\n- when the host later sends @ input, treat it as runtime feedback\n- if you need user clarification, emit !e E_CLARIFY question\n- do not output prose outside AIX\n- if blocked for another reason, emit !e CODE message\n\nReturn AIX only.\n",
    );

    prompt
}

pub fn call_remote_model(config: &RemoteRequestConfig) -> Result<RemoteCallResult, RemoteError> {
    if config.base_url.trim().is_empty() {
        return Err(RemoteError::Config("remote base URL is empty".to_string()));
    }
    if config.api_key.trim().is_empty() {
        return Err(RemoteError::Config("remote API key is empty".to_string()));
    }
    if config.model.trim().is_empty() {
        return Err(RemoteError::Config(
            "remote model name is empty".to_string(),
        ));
    }
    if config.messages.is_empty() {
        return Err(RemoteError::Config(
            "remote message list is empty".to_string(),
        ));
    }

    let endpoint = chat_completions_endpoint(&config.base_url);
    let client = Client::builder()
        .timeout(Duration::from_secs(config.timeout_secs))
        .build()
        .map_err(|err| RemoteError::Transport(format!("failed to build HTTP client: {err}")))?;

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let auth_value =
        HeaderValue::from_str(&format!("Bearer {}", config.api_key)).map_err(|err| {
            RemoteError::Config(format!("invalid API key for Authorization header: {err}"))
        })?;
    headers.insert(AUTHORIZATION, auth_value);

    let payload = ChatCompletionsRequest {
        model: config.model.clone(),
        temperature: config.temperature,
        messages: config
            .messages
            .iter()
            .map(|message| ChatMessage {
                role: message.role.clone(),
                content: message.content.clone(),
            })
            .collect(),
    };

    let response = client
        .post(endpoint)
        .headers(headers)
        .json(&payload)
        .send()
        .map_err(|err| RemoteError::Transport(format!("remote request failed: {err}")))?;

    let status = response.status();
    let body = response
        .text()
        .map_err(|err| RemoteError::Transport(format!("failed to read remote response: {err}")))?;

    if !status.is_success() {
        let message = parse_api_error_message(&body).unwrap_or_else(|| body.clone());
        return Err(RemoteError::Api(format!(
            "remote API returned HTTP {}: {}",
            status.as_u16(),
            message.trim()
        )));
    }

    let parsed: ChatCompletionsResponse = serde_json::from_str(&body).map_err(|err| {
        RemoteError::Response(format!("failed to parse remote JSON response: {err}"))
    })?;

    let choice = parsed.choices.into_iter().next().ok_or_else(|| {
        RemoteError::Response("remote response did not contain any choices".to_string())
    })?;

    let text = choice.message.content.flatten().trim().to_string();
    if text.is_empty() {
        return Err(RemoteError::Response(
            "remote response content was empty".to_string(),
        ));
    }

    let prompt_estimated_tokens = estimate_token_count(
        &config
            .messages
            .iter()
            .map(|message| format!("{}:\n{}", message.role, message.content))
            .collect::<Vec<_>>()
            .join("\n\n"),
    );
    let completion_estimated_tokens = estimate_token_count(&text);
    let usage = parsed.usage.map(|usage| RemoteApiUsage {
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
    });

    Ok(RemoteCallResult {
        content: text,
        prompt_estimated_tokens,
        completion_estimated_tokens,
        usage,
    })
}

pub fn extract_aix_candidate(response_text: &str) -> Option<String> {
    let lines: Vec<&str> = response_text.lines().collect();

    if let Some(block) = extract_fenced_block(&lines) {
        let candidate = block.trim().to_string();
        if !candidate.is_empty() {
            return Some(candidate);
        }
    }

    extract_from_first_command(&lines)
}

pub fn render_repair_user_prompt(
    original_user_prompt: &str,
    previous_response: &str,
    failure: &str,
) -> String {
    format!(
        "The previous response was invalid or incomplete AIX.\n\nOriginal task:\n{original_user_prompt}\n\nFailure:\n{failure}\n\nPrevious response:\n{previous_response}\n\nReturn corrected AIX only.\nRules:\n- no Markdown fences\n- no explanations\n- start with !v 1\n- include the actions needed to complete the task\n- if the task cannot be completed, emit !e CODE message\n"
    )
}

pub fn render_dialogue_repair_user_prompt(
    original_turn_input: &str,
    previous_response: &str,
    failure: &str,
) -> String {
    format!(
        "The previous assistant turn was invalid or incomplete AIX request output.\n\nCurrent turn input:\n{original_turn_input}\n\nFailure:\n{failure}\n\nPrevious assistant response:\n{previous_response}\n\nReturn corrected AIX request-turn output only.\nRules:\n- no Markdown fences\n- no explanations\n- start with !v 1\n- emit exactly one !-prefixed AIX program\n- do not emit @ commands\n- if blocked, emit !e CODE message\n"
    )
}

pub fn format_remote_token_stats(attempt: usize, result: &RemoteCallResult) -> String {
    match &result.usage {
        Some(usage) => {
            let prompt = usage
                .prompt_tokens
                .map(|value| value.to_string())
                .unwrap_or_else(|| format!("~{}", result.prompt_estimated_tokens));
            let completion = usage
                .completion_tokens
                .map(|value| value.to_string())
                .unwrap_or_else(|| format!("~{}", result.completion_estimated_tokens));
            let total = usage
                .total_tokens
                .map(|value| value.to_string())
                .unwrap_or_else(|| {
                    format!(
                        "~{}",
                        result.prompt_estimated_tokens + result.completion_estimated_tokens
                    )
                });
            format!(
                "ATTEMPT {} TOKENS request={} response={} total={} source=api",
                attempt, prompt, completion, total
            )
        }
        None => format!(
            "ATTEMPT {} TOKENS request~={} response~={} total~={} source=estimated",
            attempt,
            result.prompt_estimated_tokens,
            result.completion_estimated_tokens,
            result.prompt_estimated_tokens + result.completion_estimated_tokens
        ),
    }
}

fn blank_if_empty(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.is_empty() { "(none)" } else { value }
}

fn chat_completions_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

fn parse_api_error_message(body: &str) -> Option<String> {
    serde_json::from_str::<ApiErrorEnvelope>(body)
        .ok()
        .map(|envelope| envelope.error.message)
        .filter(|message| !message.trim().is_empty())
}

#[derive(Debug, Serialize)]
struct ChatCompletionsRequest {
    model: String,
    temperature: f32,
    messages: Vec<ChatMessage>,
}

#[derive(Debug, Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionsResponse {
    choices: Vec<ChatChoice>,
    usage: Option<ApiUsage>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Debug, Deserialize)]
struct ChatResponseMessage {
    content: ResponseContent,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ResponseContent {
    Text(String),
    Parts(Vec<ResponsePart>),
}

impl ResponseContent {
    fn flatten(self) -> String {
        match self {
            ResponseContent::Text(text) => text,
            ResponseContent::Parts(parts) => parts
                .into_iter()
                .filter_map(|part| match part {
                    ResponsePart::Text { text, .. } => Some(text),
                    ResponsePart::Other => None,
                })
                .collect::<Vec<_>>()
                .join(""),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ResponsePart {
    Text {
        #[serde(rename = "type")]
        _kind: String,
        text: String,
    },
    Other,
}

#[derive(Debug, Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    message: String,
}

#[derive(Debug, Deserialize)]
struct ApiUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

fn extract_fenced_block(lines: &[&str]) -> Option<String> {
    let mut inside = false;
    let mut block = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if inside {
                let joined = block.join("\n");
                if joined
                    .lines()
                    .any(|candidate| candidate.trim_start().starts_with('!'))
                {
                    return Some(joined);
                }
                block.clear();
                inside = false;
            } else {
                inside = true;
                block.clear();
            }
            continue;
        }

        if inside {
            block.push((*line).to_string());
        }
    }

    None
}

fn extract_from_first_command(lines: &[&str]) -> Option<String> {
    let start = lines
        .iter()
        .position(|line| line.trim_start().starts_with('!'))?;

    let mut collected = Vec::new();
    let mut in_block = false;

    for line in &lines[start..] {
        let trimmed = line.trim_end();
        let stripped = line.trim_start();

        if in_block {
            collected.push(trimmed.to_string());
            if stripped == "!." {
                in_block = false;
            }
            continue;
        }

        if trimmed.is_empty() {
            collected.push(String::new());
            continue;
        }

        if !stripped.starts_with('!') {
            break;
        }

        collected.push(trimmed.to_string());
        if trimmed.ends_with(':') {
            in_block = true;
        }
    }

    let candidate = collected.join("\n").trim().to_string();
    if candidate.is_empty() {
        None
    } else {
        Some(candidate)
    }
}

fn estimate_token_count(text: &str) -> usize {
    let mut total = 0usize;
    let mut ascii_run = 0usize;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            ascii_run += 1;
            continue;
        }

        if ascii_run > 0 {
            total += ascii_run.div_ceil(4);
            ascii_run = 0;
        }

        if ch.is_whitespace() {
            continue;
        }

        total += 1;
    }

    if ascii_run > 0 {
        total += ascii_run.div_ceil(4);
    }

    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_user_prompt_sections() {
        let prompt = render_remote_user_prompt(&RemotePromptInput {
            task: "create a file".to_string(),
            tools: "echo".to_string(),
            context_refs: "mem:goal".to_string(),
            workdir: "G:\\rust\\ai_dsl".to_string(),
            examples: String::new(),
        });

        assert!(prompt.contains("Task:\ncreate a file"));
        assert!(prompt.contains("Available tools:\necho"));
        assert!(prompt.contains("Available context refs:\nmem:goal"));
        assert!(prompt.contains("Working directory:\nG:\\rust\\ai_dsl"));
        assert!(!prompt.contains("Reference AIX examples:"));
    }

    #[test]
    fn renders_examples_only_when_present() {
        let prompt = render_remote_user_prompt(&RemotePromptInput {
            task: "create a file".to_string(),
            tools: "echo".to_string(),
            context_refs: "mem:goal".to_string(),
            workdir: "G:\\rust\\ai_dsl".to_string(),
            examples: "Example:\n!v 1".to_string(),
        });

        assert!(prompt.contains("Reference AIX examples:"));
        assert!(prompt.contains("Example:\n!v 1"));
    }

    #[test]
    fn renders_dialogue_prompt_sections() {
        let prompt = render_dialogue_user_prompt(&RemotePromptInput {
            task: "inspect the workspace".to_string(),
            tools: "echo".to_string(),
            context_refs: "mem:goal".to_string(),
            workdir: "G:\\rust\\ai_dsl".to_string(),
            examples: String::new(),
        });

        assert!(prompt.contains("Task:\ninspect the workspace"));
        assert!(prompt.contains("Available tools:\necho"));
        assert!(prompt.contains("Available context refs:\nmem:goal"));
        assert!(prompt.contains("Turn rules:"));
        assert!(prompt.contains("use ! commands only"));
        assert!(prompt.contains("emit !e E_CLARIFY question"));
    }

    #[test]
    fn appends_chat_completions_endpoint_when_needed() {
        assert_eq!(
            chat_completions_endpoint("https://example.com/v1"),
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_endpoint("https://example.com/v1/chat/completions"),
            "https://example.com/v1/chat/completions"
        );
    }

    #[test]
    fn flattens_string_or_parts_content() {
        let text = ResponseContent::Text("!v 1".to_string()).flatten();
        assert_eq!(text, "!v 1");

        let parts = ResponseContent::Parts(vec![
            ResponsePart::Text {
                _kind: "output_text".to_string(),
                text: "!v 1\n".to_string(),
            },
            ResponsePart::Text {
                _kind: "output_text".to_string(),
                text: "!s done".to_string(),
            },
        ])
        .flatten();

        assert_eq!(parts, "!v 1\n!s done");
    }

    #[test]
    fn extracts_aix_from_fenced_block() {
        let response = "Here is the program:\n```aix\n!v 1\n!s done\n```\nthanks";
        let extracted = extract_aix_candidate(response).expect("candidate should exist");
        assert_eq!(extracted, "!v 1\n!s done");
    }

    #[test]
    fn extracts_aix_after_leading_prose() {
        let response = "I will do it.\n!v 1\n!h start\n!s done\nTrailing prose";
        let extracted = extract_aix_candidate(response).expect("candidate should exist");
        assert_eq!(extracted, "!v 1\n!h start\n!s done");
    }

    #[test]
    fn repair_prompt_contains_failure_and_response() {
        let prompt =
            render_repair_user_prompt("Task:\ncreate a file", "!v 1\n!s done", "parse error");
        assert!(prompt.contains("parse error"));
        assert!(prompt.contains("!v 1\n!s done"));
        assert!(prompt.contains("Return corrected AIX only."));
    }

    #[test]
    fn dialogue_repair_prompt_mentions_request_turn_rules() {
        let prompt = render_dialogue_repair_user_prompt(
            "@v 1\n@c prev:stdout:\nhello\n@.",
            "!v 1\n!s done",
            "validation error",
        );
        assert!(prompt.contains("invalid or incomplete AIX request output"));
        assert!(prompt.contains("do not emit @ commands"));
        assert!(prompt.contains("validation error"));
    }

    #[test]
    fn estimates_tokens_non_zero_for_mixed_text() {
        let count = estimate_token_count("!v 1\n!w src/main.rs:\nfn main() {}\n!.");
        assert!(count > 0);
    }

    #[test]
    fn formats_api_token_stats() {
        let line = format_remote_token_stats(
            2,
            &RemoteCallResult {
                content: "!v 1".to_string(),
                prompt_estimated_tokens: 10,
                completion_estimated_tokens: 3,
                usage: Some(RemoteApiUsage {
                    prompt_tokens: Some(12),
                    completion_tokens: Some(4),
                    total_tokens: Some(16),
                }),
            },
        );

        assert_eq!(
            line,
            "ATTEMPT 2 TOKENS request=12 response=4 total=16 source=api"
        );
    }

    #[test]
    fn formats_estimated_token_stats() {
        let line = format_remote_token_stats(
            1,
            &RemoteCallResult {
                content: "!v 1".to_string(),
                prompt_estimated_tokens: 20,
                completion_estimated_tokens: 5,
                usage: None,
            },
        );

        assert_eq!(
            line,
            "ATTEMPT 1 TOKENS request~=20 response~=5 total~=25 source=estimated"
        );
    }
}
