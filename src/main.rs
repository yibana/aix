use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ai_dsl::{
    DEFAULT_DIALOGUE_SYSTEM_PROMPT, DEFAULT_REMOTE_SYSTEM_PROMPT, ErrorReport, LineText, Program,
    RemoteCallResult, RemoteChatMessage, RemotePromptInput, RemoteRequestConfig, ResponseProgram,
    ResponseStatement, Runtime, Statement, ToolArgs, ToolCall, ValidationOptions,
    call_remote_model, extract_aix_candidate, parse_program, parse_response_program,
    render_dialogue_repair_user_prompt, render_dialogue_user_prompt, render_remote_user_prompt,
    render_repair_user_prompt, validate_program,
};
use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{execute, queue};
use serde::Serialize;

fn main() {
    if let Err(err) = run_cli() {
        eprintln!("{err}");
        process::exit(1);
    }
}

fn run_cli() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("dialogue")) {
        return run_dialogue_cli(&args[1..]);
    }
    if matches!(args.first().map(String::as_str), Some("remote")) {
        return run_remote_cli(&args[1..]);
    }
    if matches!(args.first().map(String::as_str), Some("eval")) {
        return run_eval_cli(&args[1..]);
    }
    run_local_cli(&args)
}

fn run_local_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut show_ast = false;
    let mut check_only = false;
    let mut allow_unknown_tools = false;
    let mut require_version = false;
    let mut input_path: Option<String> = None;

    for arg in args {
        match arg.as_str() {
            "--ast" => show_ast = true,
            "--check" => check_only = true,
            "--allow-unknown-tools" => allow_unknown_tools = true,
            "--require-version" => require_version = true,
            _ if input_path.is_none() => input_path = Some(arg.clone()),
            _ => {
                return Err("usage: ai_dsl [--ast] [--check] [--allow-unknown-tools] [--require-version] [file]".into());
            }
        }
    }

    let source = read_source(input_path.as_deref())?;
    let program = parse_program(&source)?;

    if check_only {
        let options = ValidationOptions {
            require_version,
            allow_unknown_tools,
        };
        validate_program(&program, &options)?;
        println!("VALID");
        return Ok(());
    }

    if show_ast {
        println!("{program:#?}");
        return Ok(());
    }

    let cwd = env::current_dir()?;
    let mut runtime = Runtime::new(cwd);
    let events = runtime.run(&program)?;
    for event in events {
        println!("{}", event.render());
    }

    Ok(())
}

#[derive(Debug, Clone, Serialize)]
struct AttemptReport {
    attempt: usize,
    success: bool,
    failure_category: Option<String>,
    failure_message: Option<String>,
    latency_ms: u128,
    request_tokens: u64,
    response_tokens: u64,
    total_tokens: u64,
    token_source: String,
    raw_response_path: Option<String>,
    extracted_aix_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RemoteExecutionReport {
    model: String,
    success: bool,
    attempts_used: usize,
    attempts: Vec<AttemptReport>,
    total_latency_ms: u128,
    total_request_tokens: u64,
    total_response_tokens: u64,
    total_tokens: u64,
    final_output_path: Option<String>,
    final_failure_category: Option<String>,
    final_failure_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct EvalRunRecord {
    model: String,
    run_index: usize,
    success: bool,
    attempts_used: usize,
    total_latency_ms: u128,
    total_request_tokens: u64,
    total_response_tokens: u64,
    total_tokens: u64,
    final_output_path: Option<String>,
    final_failure_category: Option<String>,
    final_failure_message: Option<String>,
    attempts: Vec<AttemptReport>,
}

#[derive(Debug, Clone, Serialize)]
struct ModelEvalSummary {
    model: String,
    runs_total: usize,
    runs_succeeded: usize,
    runs_failed: usize,
    first_try_successes: usize,
    retry_successes: usize,
    success_rate: f64,
    first_try_success_rate: f64,
    avg_attempts_per_run: f64,
    avg_latency_ms_per_run: f64,
    total_request_tokens: u64,
    total_response_tokens: u64,
    total_tokens: u64,
    avg_total_tokens_per_run: f64,
    failure_categories: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
struct EvalReport {
    generated_at_unix_secs: u64,
    repeats: usize,
    max_retries: usize,
    task_source: String,
    models: Vec<ModelEvalSummary>,
    runs: Vec<EvalRunRecord>,
}

#[derive(Debug, Clone, Serialize)]
struct DialogueTurnReport {
    turn: usize,
    attempts_used: usize,
    success: bool,
    request_path: Option<String>,
    response_path: Option<String>,
    total_latency_ms: u128,
    total_request_tokens: u64,
    total_response_tokens: u64,
    total_tokens: u64,
    model_error: bool,
    observation_request: bool,
    clarification_requested: bool,
    policy_blocked: bool,
    user_prompt: Option<String>,
    user_reply: Option<String>,
    attempts: Vec<AttemptReport>,
}

#[derive(Debug, Clone, Serialize)]
struct DialogueReport {
    model: String,
    turns_completed: usize,
    success: bool,
    stop_reason: String,
    total_latency_ms: u128,
    total_request_tokens: u64,
    total_response_tokens: u64,
    total_tokens: u64,
    turns: Vec<DialogueTurnReport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClarificationRequest {
    line: usize,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RiskyAction {
    line: usize,
    summary: String,
    reason: String,
}

struct MenuOption<'a> {
    key: &'a str,
    label: &'a str,
    description: &'a str,
}

struct RawModeGuard;

impl RawModeGuard {
    fn enable() -> Result<Self, Box<dyn std::error::Error>> {
        terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

fn run_remote_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut task: Option<String> = None;
    let mut task_file: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut tools_file: Option<String> = None;
    let mut context_file: Option<String> = None;
    let mut examples_file: Option<String> = None;
    let mut system_prompt_file: Option<String> = None;
    let mut base_url: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut model: Option<String> = None;
    let mut workdir: Option<String> = None;
    let mut temperature = 0.0f32;
    let mut timeout_secs = 60u64;
    let mut allow_unknown_tools = false;
    let mut max_retries = 1usize;

    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--task" => {
                task = Some(next_value(args, &mut index, "--task")?);
            }
            "--task-file" => {
                task_file = Some(next_value(args, &mut index, "--task-file")?);
            }
            "--out" => {
                out_path = Some(next_value(args, &mut index, "--out")?);
            }
            "--tools-file" => {
                tools_file = Some(next_value(args, &mut index, "--tools-file")?);
            }
            "--context-file" => {
                context_file = Some(next_value(args, &mut index, "--context-file")?);
            }
            "--examples-file" => {
                examples_file = Some(next_value(args, &mut index, "--examples-file")?);
            }
            "--system-prompt-file" => {
                system_prompt_file = Some(next_value(args, &mut index, "--system-prompt-file")?);
            }
            "--base-url" => {
                base_url = Some(next_value(args, &mut index, "--base-url")?);
            }
            "--api-key" => {
                api_key = Some(next_value(args, &mut index, "--api-key")?);
            }
            "--model" => {
                model = Some(next_value(args, &mut index, "--model")?);
            }
            "--workdir" => {
                workdir = Some(next_value(args, &mut index, "--workdir")?);
            }
            "--temperature" => {
                temperature = next_value(args, &mut index, "--temperature")?.parse()?;
            }
            "--timeout-secs" => {
                timeout_secs = next_value(args, &mut index, "--timeout-secs")?.parse()?;
            }
            "--max-retries" => {
                max_retries = next_value(args, &mut index, "--max-retries")?.parse()?;
            }
            "--allow-unknown-tools" => {
                allow_unknown_tools = true;
            }
            other => {
                return Err(format!(
                    "usage: ai_dsl remote --task TEXT|--task-file PATH --out PATH [--tools-file PATH] [--context-file PATH] [--examples-file PATH] [--system-prompt-file PATH] [--base-url URL] [--api-key KEY] [--model NAME] [--workdir PATH] [--temperature N] [--timeout-secs N] [--max-retries N] [--allow-unknown-tools]\nunknown argument: {other}"
                )
                .into());
            }
        }
        index += 1;
    }

    if task.is_some() && task_file.is_some() {
        return Err("use either --task or --task-file, not both".into());
    }

    let task = match (task, task_file) {
        (Some(value), None) => value,
        (None, Some(path)) => fs::read_to_string(path)?,
        (None, None) => return Err("remote mode requires --task or --task-file".into()),
        (Some(_), Some(_)) => unreachable!(),
    };

    let out_path = out_path.ok_or("remote mode requires --out")?;
    let tools = read_optional_file(tools_file.as_deref())?;
    let context_refs = read_optional_file(context_file.as_deref())?;
    let examples = read_optional_file(examples_file.as_deref())?;
    let workdir = match workdir {
        Some(path) => path,
        None => env::current_dir()?.display().to_string(),
    };
    let system_prompt = match system_prompt_file {
        Some(path) => fs::read_to_string(path)?,
        None => DEFAULT_REMOTE_SYSTEM_PROMPT.to_string(),
    };

    let initial_prompt = render_remote_user_prompt(&RemotePromptInput {
        task,
        tools,
        context_refs,
        workdir,
        examples,
    });

    let config = RemoteRequestConfig {
        base_url: cli_or_env(base_url, "AIX_REMOTE_BASE_URL")?,
        api_key: cli_or_env(api_key, "AIX_REMOTE_API_KEY")?,
        model: cli_or_env(model, "AIX_REMOTE_MODEL")?,
        messages: vec![
            RemoteChatMessage::system(system_prompt),
            RemoteChatMessage::user(initial_prompt.clone()),
        ],
        temperature,
        timeout_secs,
    };

    let out_path = PathBuf::from(out_path);
    let validation_options = ValidationOptions {
        require_version: true,
        allow_unknown_tools,
    };
    let report = run_remote_execution(
        &config,
        &initial_prompt,
        &validation_options,
        &out_path,
        max_retries,
        render_repair_user_prompt,
    )?;

    for attempt in &report.attempts {
        print_attempt_token_stats(attempt);

        if let Some(message) = &attempt.failure_message {
            eprintln!("ATTEMPT {} FAILED: {}", attempt.attempt, message);
        }
    }

    if report.success {
        if let Some(path) = &report.final_output_path {
            println!("SAVED {}", path);
        }
        println!("VALID");
        println!("ATTEMPT {}", report.attempts_used);
        Ok(())
    } else {
        Err(format!(
            "remote model did not produce valid AIX after {} attempt(s): {}",
            report.attempts_used,
            report
                .final_failure_message
                .unwrap_or_else(|| "unknown failure".to_string())
        )
        .into())
    }
}

fn run_eval_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut task: Option<String> = None;
    let mut task_file: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut models: Vec<String> = Vec::new();
    let mut models_file: Option<String> = None;
    let mut tools_file: Option<String> = None;
    let mut context_file: Option<String> = None;
    let mut examples_file: Option<String> = None;
    let mut system_prompt_file: Option<String> = None;
    let mut base_url: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut workdir: Option<String> = None;
    let mut temperature = 0.0f32;
    let mut timeout_secs = 60u64;
    let mut allow_unknown_tools = false;
    let mut max_retries = 1usize;
    let mut repeats = 3usize;

    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--task" => {
                task = Some(next_value(args, &mut index, "--task")?);
            }
            "--task-file" => {
                task_file = Some(next_value(args, &mut index, "--task-file")?);
            }
            "--out-dir" => {
                out_dir = Some(next_value(args, &mut index, "--out-dir")?);
            }
            "--model" => {
                models.push(next_value(args, &mut index, "--model")?);
            }
            "--models-file" => {
                models_file = Some(next_value(args, &mut index, "--models-file")?);
            }
            "--tools-file" => {
                tools_file = Some(next_value(args, &mut index, "--tools-file")?);
            }
            "--context-file" => {
                context_file = Some(next_value(args, &mut index, "--context-file")?);
            }
            "--examples-file" => {
                examples_file = Some(next_value(args, &mut index, "--examples-file")?);
            }
            "--system-prompt-file" => {
                system_prompt_file = Some(next_value(args, &mut index, "--system-prompt-file")?);
            }
            "--base-url" => {
                base_url = Some(next_value(args, &mut index, "--base-url")?);
            }
            "--api-key" => {
                api_key = Some(next_value(args, &mut index, "--api-key")?);
            }
            "--workdir" => {
                workdir = Some(next_value(args, &mut index, "--workdir")?);
            }
            "--temperature" => {
                temperature = next_value(args, &mut index, "--temperature")?.parse()?;
            }
            "--timeout-secs" => {
                timeout_secs = next_value(args, &mut index, "--timeout-secs")?.parse()?;
            }
            "--max-retries" => {
                max_retries = next_value(args, &mut index, "--max-retries")?.parse()?;
            }
            "--repeats" => {
                repeats = next_value(args, &mut index, "--repeats")?.parse()?;
            }
            "--allow-unknown-tools" => {
                allow_unknown_tools = true;
            }
            other => {
                return Err(format!(
                    "usage: ai_dsl eval --task TEXT|--task-file PATH --out-dir PATH [--model NAME]... [--models-file PATH] [--tools-file PATH] [--context-file PATH] [--examples-file PATH] [--system-prompt-file PATH] [--base-url URL] [--api-key KEY] [--workdir PATH] [--temperature N] [--timeout-secs N] [--max-retries N] [--repeats N] [--allow-unknown-tools]\nunknown argument: {other}"
                )
                .into());
            }
        }
        index += 1;
    }

    if task.is_some() && task_file.is_some() {
        return Err("use either --task or --task-file, not both".into());
    }

    let task_text = match (&task, &task_file) {
        (Some(value), None) => value.clone(),
        (None, Some(path)) => fs::read_to_string(path)?,
        (None, None) => return Err("eval mode requires --task or --task-file".into()),
        (Some(_), Some(_)) => unreachable!(),
    };

    if let Some(path) = models_file {
        models.extend(load_models_file(&path)?);
    }
    if models.is_empty() {
        return Err("eval mode requires at least one --model or --models-file".into());
    }

    let out_dir = PathBuf::from(out_dir.ok_or("eval mode requires --out-dir")?);
    fs::create_dir_all(&out_dir)?;

    let tools = read_optional_file(tools_file.as_deref())?;
    let context_refs = read_optional_file(context_file.as_deref())?;
    let examples = read_optional_file(examples_file.as_deref())?;
    let workdir = match workdir {
        Some(path) => path,
        None => env::current_dir()?.display().to_string(),
    };
    let system_prompt = match system_prompt_file {
        Some(path) => fs::read_to_string(path)?,
        None => DEFAULT_REMOTE_SYSTEM_PROMPT.to_string(),
    };
    let base_url = cli_or_env(base_url, "AIX_REMOTE_BASE_URL")?;
    let api_key = cli_or_env(api_key, "AIX_REMOTE_API_KEY")?;

    let initial_prompt = render_remote_user_prompt(&RemotePromptInput {
        task: task_text,
        tools,
        context_refs,
        workdir,
        examples,
    });
    let validation_options = ValidationOptions {
        require_version: true,
        allow_unknown_tools,
    };

    let mut runs = Vec::new();
    for model in &models {
        for run_index in 1..=repeats {
            let run_dir = out_dir
                .join(sanitize_path_component(model))
                .join(format!("run-{run_index:03}"));
            fs::create_dir_all(&run_dir)?;
            let out_path = run_dir.join("response.aix");

            let config = RemoteRequestConfig {
                base_url: base_url.clone(),
                api_key: api_key.clone(),
                model: model.clone(),
                messages: vec![
                    RemoteChatMessage::system(system_prompt.clone()),
                    RemoteChatMessage::user(initial_prompt.clone()),
                ],
                temperature,
                timeout_secs,
            };

            let report = run_remote_execution(
                &config,
                &initial_prompt,
                &validation_options,
                &out_path,
                max_retries,
                render_repair_user_prompt,
            )?;

            for attempt in &report.attempts {
                println!(
                    "EVAL model={} run={}/{} {}",
                    model,
                    run_index,
                    repeats,
                    render_attempt_token_stats(attempt)
                );
                if let Some(message) = &attempt.failure_message {
                    eprintln!(
                        "EVAL model={} run={}/{} ATTEMPT {} FAILED: {}",
                        model, run_index, repeats, attempt.attempt, message
                    );
                }
            }

            println!(
                "EVAL model={} run={}/{} success={} attempts={} total_tokens={} latency_ms={}",
                model,
                run_index,
                repeats,
                report.success,
                report.attempts_used,
                report.total_tokens,
                report.total_latency_ms
            );

            runs.push(EvalRunRecord {
                model: model.clone(),
                run_index,
                success: report.success,
                attempts_used: report.attempts_used,
                total_latency_ms: report.total_latency_ms,
                total_request_tokens: report.total_request_tokens,
                total_response_tokens: report.total_response_tokens,
                total_tokens: report.total_tokens,
                final_output_path: report.final_output_path,
                final_failure_category: report.final_failure_category,
                final_failure_message: report.final_failure_message,
                attempts: report.attempts,
            });
        }
    }

    let model_summaries = build_model_summaries(&models, &runs);
    let report = EvalReport {
        generated_at_unix_secs: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        repeats,
        max_retries,
        task_source: task_file.unwrap_or_else(|| "<inline>".to_string()),
        models: model_summaries,
        runs,
    };

    write_eval_report(&out_dir, &report)?;
    println!("REPORT {}", out_dir.display());
    Ok(())
}

fn run_dialogue_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut task: Option<String> = None;
    let mut task_file: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut tools_file: Option<String> = None;
    let mut context_file: Option<String> = None;
    let mut examples_file: Option<String> = None;
    let mut system_prompt_file: Option<String> = None;
    let mut base_url: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut model: Option<String> = None;
    let mut workdir: Option<String> = None;
    let mut temperature = 0.0f32;
    let mut timeout_secs = 60u64;
    let mut allow_unknown_tools = false;
    let mut max_retries = 1usize;
    let mut max_turns = 8usize;

    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--task" => {
                task = Some(next_value(args, &mut index, "--task")?);
            }
            "--task-file" => {
                task_file = Some(next_value(args, &mut index, "--task-file")?);
            }
            "--out-dir" => {
                out_dir = Some(next_value(args, &mut index, "--out-dir")?);
            }
            "--tools-file" => {
                tools_file = Some(next_value(args, &mut index, "--tools-file")?);
            }
            "--context-file" => {
                context_file = Some(next_value(args, &mut index, "--context-file")?);
            }
            "--examples-file" => {
                examples_file = Some(next_value(args, &mut index, "--examples-file")?);
            }
            "--system-prompt-file" => {
                system_prompt_file = Some(next_value(args, &mut index, "--system-prompt-file")?);
            }
            "--base-url" => {
                base_url = Some(next_value(args, &mut index, "--base-url")?);
            }
            "--api-key" => {
                api_key = Some(next_value(args, &mut index, "--api-key")?);
            }
            "--model" => {
                model = Some(next_value(args, &mut index, "--model")?);
            }
            "--workdir" => {
                workdir = Some(next_value(args, &mut index, "--workdir")?);
            }
            "--temperature" => {
                temperature = next_value(args, &mut index, "--temperature")?.parse()?;
            }
            "--timeout-secs" => {
                timeout_secs = next_value(args, &mut index, "--timeout-secs")?.parse()?;
            }
            "--max-retries" => {
                max_retries = next_value(args, &mut index, "--max-retries")?.parse()?;
            }
            "--max-turns" => {
                max_turns = next_value(args, &mut index, "--max-turns")?.parse()?;
            }
            "--allow-unknown-tools" => {
                allow_unknown_tools = true;
            }
            other => {
                return Err(format!(
                    "usage: ai_dsl dialogue --task TEXT|--task-file PATH --out-dir PATH [--tools-file PATH] [--context-file PATH] [--examples-file PATH] [--system-prompt-file PATH] [--base-url URL] [--api-key KEY] [--model NAME] [--workdir PATH] [--temperature N] [--timeout-secs N] [--max-retries N] [--max-turns N] [--allow-unknown-tools]\nunknown argument: {other}"
                )
                .into());
            }
        }
        index += 1;
    }

    if task.is_some() && task_file.is_some() {
        return Err("use either --task or --task-file, not both".into());
    }

    let task = match (task, task_file) {
        (Some(value), None) => value,
        (None, Some(path)) => fs::read_to_string(path)?,
        (None, None) => return Err("dialogue mode requires --task or --task-file".into()),
        (Some(_), Some(_)) => unreachable!(),
    };

    let out_dir = PathBuf::from(out_dir.ok_or("dialogue mode requires --out-dir")?);
    fs::create_dir_all(&out_dir)?;

    let tools = read_optional_file(tools_file.as_deref())?;
    let context_refs = read_optional_file(context_file.as_deref())?;
    let examples = read_optional_file(examples_file.as_deref())?;
    let workdir = match workdir {
        Some(path) => path,
        None => env::current_dir()?.display().to_string(),
    };
    let runtime_root = PathBuf::from(&workdir);
    let system_prompt = match system_prompt_file {
        Some(path) => fs::read_to_string(path)?,
        None => DEFAULT_DIALOGUE_SYSTEM_PROMPT.to_string(),
    };
    let initial_prompt = render_dialogue_user_prompt(&RemotePromptInput {
        task,
        tools,
        context_refs,
        workdir: workdir.clone(),
        examples,
    });
    let base_url = cli_or_env(base_url, "AIX_REMOTE_BASE_URL")?;
    let api_key = cli_or_env(api_key, "AIX_REMOTE_API_KEY")?;
    let model = cli_or_env(model, "AIX_REMOTE_MODEL")?;
    let validation_options = ValidationOptions {
        require_version: true,
        allow_unknown_tools,
    };

    let mut messages = vec![
        RemoteChatMessage::system(system_prompt),
        RemoteChatMessage::user(initial_prompt.clone()),
    ];
    let mut runtime = Runtime::new(runtime_root);
    let mut turns = Vec::new();
    let mut stop_reason = "max turns reached".to_string();
    let mut success = false;

    for turn in 1..=max_turns {
        let turn_dir = out_dir.join(format!("turn-{turn:03}"));
        fs::create_dir_all(&turn_dir)?;
        let request_path = turn_dir.join("request.aix");
        let active_user_prompt = last_user_message(&messages)
            .map(str::to_string)
            .unwrap_or_else(|| initial_prompt.clone());
        let config = RemoteRequestConfig {
            base_url: base_url.clone(),
            api_key: api_key.clone(),
            model: model.clone(),
            messages: messages.clone(),
            temperature,
            timeout_secs,
        };
        let report = run_remote_execution(
            &config,
            &active_user_prompt,
            &validation_options,
            &request_path,
            max_retries,
            render_dialogue_repair_user_prompt,
        )?;

        for attempt in &report.attempts {
            println!("TURN {} {}", turn, render_attempt_token_stats(attempt));
            if let Some(message) = &attempt.failure_message {
                eprintln!(
                    "TURN {} ATTEMPT {} FAILED: {}",
                    turn, attempt.attempt, message
                );
            }
        }

        if !report.success {
            turns.push(DialogueTurnReport {
                turn,
                attempts_used: report.attempts_used,
                success: false,
                request_path: None,
                response_path: None,
                total_latency_ms: report.total_latency_ms,
                total_request_tokens: report.total_request_tokens,
                total_response_tokens: report.total_response_tokens,
                total_tokens: report.total_tokens,
                model_error: false,
                observation_request: false,
                clarification_requested: false,
                policy_blocked: false,
                user_prompt: None,
                user_reply: None,
                attempts: report.attempts,
            });
            stop_reason = report
                .final_failure_message
                .unwrap_or_else(|| "remote generation failed".to_string());
            break;
        }

        let request_source = fs::read_to_string(&request_path)?;
        let program = parse_program(&request_source)?;
        let clarification_request = extract_clarification_request(&program);
        let risky_actions = if clarification_request.is_none() {
            collect_risky_actions(&program)
        } else {
            Vec::new()
        };

        let response;
        let mut saw_observation_request = false;
        let mut saw_model_error = false;
        let mut user_requested_stop = false;
        let mut force_follow_up = false;
        let mut clarification_requested = false;
        let mut policy_blocked = false;
        let mut user_prompt = None;
        let mut user_reply = None;

        if let Some(request) = clarification_request {
            clarification_requested = true;
            user_prompt = Some(request.message.clone());
            match prompt_for_clarification(&request.message)? {
                UserPromptOutcome::Stop => {
                    user_requested_stop = true;
                    response = build_question_response(
                        &request.message,
                        "User stopped the dialogue instead of answering the clarification request."
                            .to_string(),
                        "clarification not provided",
                    );
                }
                UserPromptOutcome::Reply(reply) => {
                    user_reply = Some(reply.clone());
                    response =
                        build_question_response(&request.message, reply, "clarification provided");
                    force_follow_up = true;
                }
            }
        } else {
            match review_risky_actions(&risky_actions)? {
                RiskReviewOutcome::Approve(feedback) => {
                    if let Some(text) = feedback.clone() {
                        user_reply = Some(text);
                    }
                    let mut runtime_turn = runtime.run_dialogue_turn(&program);
                    if let Some(text) = feedback {
                        insert_response_user_message(&mut runtime_turn.response, text);
                    }
                    response = runtime_turn.response;
                    saw_observation_request = runtime_turn.saw_observation_request;
                    saw_model_error = runtime_turn.saw_model_error;
                }
                RiskReviewOutcome::Block {
                    prompt,
                    reply,
                    stop,
                } => {
                    user_prompt = Some(prompt.clone());
                    user_reply = Some(reply.clone());
                    policy_blocked = true;
                    response = build_policy_block_response(&prompt, &reply);
                    force_follow_up = !stop;
                    user_requested_stop = stop;
                }
                RiskReviewOutcome::NoReviewNeeded => {
                    let runtime_turn = runtime.run_dialogue_turn(&program);
                    response = runtime_turn.response;
                    saw_observation_request = runtime_turn.saw_observation_request;
                    saw_model_error = runtime_turn.saw_model_error;
                }
            }
        }

        let response_text = response.render();
        parse_response_program(&response_text)?;
        let response_path = turn_dir.join("response.aixr");
        write_text_file(&response_path, &response_text)?;

        println!("TURN {} REQUEST {}", turn, request_path.display());
        println!("TURN {} RESPONSE {}", turn, response_path.display());

        messages.push(RemoteChatMessage::assistant(request_source));
        messages.push(RemoteChatMessage::user(response_text));

        turns.push(DialogueTurnReport {
            turn,
            attempts_used: report.attempts_used,
            success: true,
            request_path: Some(request_path.display().to_string()),
            response_path: Some(response_path.display().to_string()),
            total_latency_ms: report.total_latency_ms,
            total_request_tokens: report.total_request_tokens,
            total_response_tokens: report.total_response_tokens,
            total_tokens: report.total_tokens,
            model_error: saw_model_error,
            observation_request: saw_observation_request,
            clarification_requested,
            policy_blocked,
            user_prompt,
            user_reply,
            attempts: report.attempts,
        });

        if user_requested_stop {
            stop_reason = "stopped by user".to_string();
            break;
        }
        if saw_model_error {
            stop_reason = "model emitted !e".to_string();
            break;
        }
        if force_follow_up {
            continue;
        }
        if !saw_observation_request {
            stop_reason = "request turn completed without further observation needs".to_string();
            success = true;
            break;
        }
        if turn == max_turns {
            stop_reason = "max turns reached".to_string();
        }
    }

    let report = DialogueReport {
        model,
        turns_completed: turns.len(),
        success,
        stop_reason,
        total_latency_ms: turns.iter().map(|turn| turn.total_latency_ms).sum(),
        total_request_tokens: turns.iter().map(|turn| turn.total_request_tokens).sum(),
        total_response_tokens: turns.iter().map(|turn| turn.total_response_tokens).sum(),
        total_tokens: turns.iter().map(|turn| turn.total_tokens).sum(),
        turns,
    };
    let report_path = out_dir.join("dialogue_report.json");
    write_text_file(&report_path, &serde_json::to_string_pretty(&report)?)?;
    println!("REPORT {}", report_path.display());

    if report.success {
        Ok(())
    } else {
        Err(format!("dialogue ended without success: {}", report.stop_reason).into())
    }
}

enum UserPromptOutcome {
    Reply(String),
    Stop,
}

enum RiskReviewOutcome {
    NoReviewNeeded,
    Approve(Option<String>),
    Block {
        prompt: String,
        reply: String,
        stop: bool,
    },
}

fn insert_response_user_message(response: &mut ResponseProgram, text: String) {
    let insert_at = response
        .statements
        .iter()
        .rposition(|statement| matches!(statement, ResponseStatement::Summary(_)))
        .unwrap_or(response.statements.len());
    response.statements.insert(
        insert_at,
        ResponseStatement::User(LineText { line: 1, text }),
    );
}

fn build_question_response(question: &str, reply: String, summary: &str) -> ResponseProgram {
    ResponseProgram {
        statements: vec![
            ResponseStatement::Version(LineText {
                line: 1,
                text: "1".to_string(),
            }),
            ResponseStatement::Question(LineText {
                line: 1,
                text: question.to_string(),
            }),
            ResponseStatement::User(LineText {
                line: 1,
                text: reply,
            }),
            ResponseStatement::Summary(LineText {
                line: 1,
                text: summary.to_string(),
            }),
        ],
    }
}

fn build_policy_block_response(question: &str, reply: &str) -> ResponseProgram {
    ResponseProgram {
        statements: vec![
            ResponseStatement::Version(LineText {
                line: 1,
                text: "1".to_string(),
            }),
            ResponseStatement::Question(LineText {
                line: 1,
                text: question.to_string(),
            }),
            ResponseStatement::User(LineText {
                line: 1,
                text: reply.to_string(),
            }),
            ResponseStatement::Error(ErrorReport {
                line: 1,
                code: Some("E_POLICY".to_string()),
                message: "risky action was not approved by the user".to_string(),
            }),
            ResponseStatement::Summary(LineText {
                line: 1,
                text: "awaiting revised plan".to_string(),
            }),
        ],
    }
}

fn prompt_for_clarification(
    question: &str,
) -> Result<UserPromptOutcome, Box<dyn std::error::Error>> {
    println!("需要用户澄清：");
    println!("{question}");
    let options = [
        MenuOption {
            key: "1",
            label: "回答并继续",
            description: "输入具体回答并继续对话",
        },
        MenuOption {
            key: "2",
            label: "要求模型给默认方案",
            description: "不直接回答，让模型给出安全默认值或备选方案",
        },
        MenuOption {
            key: "3",
            label: "停止对话",
            description: "立刻结束当前 dialogue loop",
        },
    ];

    match choose_option("请选择处理方式", &options)? {
        "1" => {
            println!("请输入回答。支持多行，单独输入 . 结束，输入 /stop 终止。");
            read_multiline_user_input(true)
        }
        "2" => Ok(UserPromptOutcome::Reply(
            "User did not provide a direct clarification. Propose safe defaults or explicit alternatives."
                .to_string(),
        )),
        "3" => Ok(UserPromptOutcome::Stop),
        _ => unreachable!(),
    }
}

fn review_risky_actions(
    actions: &[RiskyAction],
) -> Result<RiskReviewOutcome, Box<dyn std::error::Error>> {
    if actions.is_empty() {
        return Ok(RiskReviewOutcome::NoReviewNeeded);
    }

    let prompt = format_risky_actions_prompt(actions);
    println!("检测到需要人工确认的风险动作：");
    println!("{prompt}");
    let options = [
        MenuOption {
            key: "1",
            label: "批准并执行",
            description: "接受本轮风险动作并继续执行",
        },
        MenuOption {
            key: "2",
            label: "拒绝并重规划",
            description: "不执行风险动作，要求模型给出替代方案",
        },
        MenuOption {
            key: "3",
            label: "补充安全约束",
            description: "输入额外限制，让模型重新规划",
        },
        MenuOption {
            key: "4",
            label: "停止对话",
            description: "终止当前 dialogue loop",
        },
    ];

    match choose_option("请选择处理方式", &options)? {
        "1" => Ok(RiskReviewOutcome::Approve(Some(
            "User approved the risky action(s) for this turn.".to_string(),
        ))),
        "2" => Ok(RiskReviewOutcome::Block {
            prompt,
            reply: "User denied the risky action(s) for this turn. Revise the plan to avoid them."
                .to_string(),
            stop: false,
        }),
        "3" => {
            println!("请输入补充约束。支持多行，单独输入 . 结束，输入 /stop 终止。");
            let reply = match read_multiline_user_input(true)? {
                UserPromptOutcome::Reply(reply) => reply,
                UserPromptOutcome::Stop => {
                    return Ok(RiskReviewOutcome::Block {
                        prompt,
                        reply: "User stopped the dialogue during risky-action review.".to_string(),
                        stop: true,
                    });
                }
            };
            Ok(RiskReviewOutcome::Block {
                prompt,
                reply: format!("User requested a safer or revised plan:\n{reply}"),
                stop: false,
            })
        }
        "4" => Ok(RiskReviewOutcome::Block {
            prompt,
            reply: "User stopped the dialogue instead of approving the risky action(s)."
                .to_string(),
            stop: true,
        }),
        _ => unreachable!(),
    }
}

fn read_multiline_user_input(
    require_text: bool,
) -> Result<UserPromptOutcome, Box<dyn std::error::Error>> {
    let mut lines = Vec::new();

    loop {
        let mut buffer = String::new();
        io::stdin().read_line(&mut buffer)?;
        if buffer.is_empty() {
            return Ok(UserPromptOutcome::Stop);
        }

        let line = buffer.trim_end_matches(['\r', '\n']).to_string();
        if lines.is_empty() && line == "/stop" {
            return Ok(UserPromptOutcome::Stop);
        }
        if lines.is_empty() && line.is_empty() && !require_text {
            return Ok(UserPromptOutcome::Reply(String::new()));
        }
        if line == "." {
            let reply = lines.join("\n").trim().to_string();
            if reply.is_empty() && require_text {
                println!("请输入至少一行内容，或输入 /stop 终止。");
                continue;
            }
            return Ok(UserPromptOutcome::Reply(reply));
        }
        lines.push(line);
    }
}

fn choose_option<'a>(
    prompt: &str,
    options: &[MenuOption<'a>],
) -> Result<&'a str, Box<dyn std::error::Error>> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        match choose_option_with_arrows(prompt, options) {
            Ok(choice) => return Ok(choice),
            Err(err) => {
                eprintln!("arrow-menu unavailable, falling back to typed selection: {err}");
            }
        }
    }

    println!("{prompt}");
    for option in options {
        println!("{}. {}: {}", option.key, option.label, option.description);
    }

    loop {
        let mut buffer = String::new();
        io::stdin().read_line(&mut buffer)?;
        let choice = buffer.trim();
        if let Some(selected) = options.iter().find(|option| option.key == choice) {
            return Ok(selected.key);
        }
        println!("无效选择，请按上下键选择后回车，或输入有效编号。");
    }
}

fn choose_option_with_arrows<'a>(
    prompt: &str,
    options: &[MenuOption<'a>],
) -> Result<&'a str, Box<dyn std::error::Error>> {
    if options.is_empty() {
        return Err("menu options cannot be empty".into());
    }

    let mut stdout = io::stdout();
    let raw_mode = RawModeGuard::enable()?;
    let mut selected = 0usize;
    let mut rendered_lines = 0usize;

    loop {
        rendered_lines = render_menu(&mut stdout, prompt, options, selected, rendered_lines)?;

        let event = event::read()?;
        if let Event::Key(key) = event {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Up => {
                    selected = if selected == 0 {
                        options.len() - 1
                    } else {
                        selected - 1
                    };
                }
                KeyCode::Down => {
                    selected = (selected + 1) % options.len();
                }
                KeyCode::Enter => {
                    clear_menu(&mut stdout, rendered_lines)?;
                    drop(raw_mode);
                    println!("已选择: {}", options[selected].label);
                    return Ok(options[selected].key);
                }
                KeyCode::Esc => {
                    clear_menu(&mut stdout, rendered_lines)?;
                    drop(raw_mode);
                    return Err("selection cancelled".into());
                }
                _ => {}
            }
        }
    }
}

fn render_menu(
    stdout: &mut io::Stdout,
    prompt: &str,
    options: &[MenuOption<'_>],
    selected: usize,
    rendered_lines: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    if rendered_lines > 0 {
        execute!(stdout, MoveUp(rendered_lines as u16), MoveToColumn(0))?;
    }
    execute!(stdout, Clear(ClearType::FromCursorDown))?;

    writeln!(stdout, "{prompt}")?;
    writeln!(stdout, "使用上下键选择，回车确认。")?;
    for (index, option) in options.iter().enumerate() {
        let marker = if index == selected { ">" } else { " " };
        writeln!(
            stdout,
            "{marker} {}. {} - {}",
            option.key, option.label, option.description
        )?;
    }
    stdout.flush()?;

    Ok(options.len() + 2)
}

fn clear_menu(
    stdout: &mut io::Stdout,
    rendered_lines: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    if rendered_lines > 0 {
        execute!(stdout, MoveUp(rendered_lines as u16), MoveToColumn(0))?;
    }
    queue!(stdout, Clear(ClearType::FromCursorDown))?;
    stdout.flush()?;
    Ok(())
}

fn extract_clarification_request(program: &Program) -> Option<ClarificationRequest> {
    let mut request = None;
    for statement in &program.statements {
        match statement {
            Statement::Version(_)
            | Statement::Human(_)
            | Statement::Log(_)
            | Statement::Summary(_) => {}
            Statement::Error(report) if is_clarification_error(report) => {
                if request.is_some() {
                    return None;
                }
                request = Some(ClarificationRequest {
                    line: report.line,
                    message: report.message.clone(),
                });
            }
            _ => return None,
        }
    }
    request
}

fn is_clarification_error(report: &ErrorReport) -> bool {
    matches!(
        report.code.as_deref(),
        Some("E_CLARIFY") | Some("E_INPUT") | Some("E_USER")
    )
}

fn collect_risky_actions(program: &Program) -> Vec<RiskyAction> {
    let mut actions = Vec::new();

    for statement in &program.statements {
        match statement {
            Statement::Exec(node) => {
                if let Some(reason) = classify_shell_risk(&node.text) {
                    actions.push(RiskyAction {
                        line: node.line,
                        summary: format!("!x {}", node.text),
                        reason,
                    });
                }
            }
            Statement::Tool(call) => {
                if let Some(reason) = classify_tool_risk(call) {
                    actions.push(RiskyAction {
                        line: call.line,
                        summary: format!("!t {}", render_tool_summary(call)),
                        reason,
                    });
                }
            }
            Statement::Write(block) => {
                if let Some(reason) = classify_path_risk("!w", &block.path) {
                    actions.push(RiskyAction {
                        line: block.line,
                        summary: format!("!w {}", block.path),
                        reason,
                    });
                }
            }
            Statement::Append(block) => {
                if let Some(reason) = classify_path_risk("!a", &block.path) {
                    actions.push(RiskyAction {
                        line: block.line,
                        summary: format!("!a {}", block.path),
                        reason,
                    });
                }
            }
            _ => {}
        }
    }

    actions
}

fn classify_shell_risk(command: &str) -> Option<String> {
    let normalized = command.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Some("shell command is empty".to_string());
    }

    let explicit_risks = [
        ("rm ", "contains a destructive delete command"),
        ("del ", "contains a destructive delete command"),
        ("remove-item", "contains a destructive delete command"),
        ("git reset", "rewrites repository state"),
        ("git checkout", "can overwrite working tree state"),
        ("git clean", "deletes untracked files"),
        ("move ", "moves filesystem state"),
        ("mv ", "moves filesystem state"),
        ("copy ", "copies filesystem state"),
        ("cp ", "copies filesystem state"),
        ("curl ", "performs network access"),
        ("wget ", "performs network access"),
        ("invoke-webrequest", "performs network access"),
        ("npm install", "modifies dependency state"),
        ("pip install", "modifies dependency state"),
        ("cargo add", "modifies dependency state"),
        ("cargo build", "modifies build artifacts"),
        ("cargo run", "executes arbitrary program code"),
        ("shutdown", "affects machine state"),
        ("stop-process", "terminates running processes"),
        ("kill ", "terminates running processes"),
    ];
    for (needle, reason) in explicit_risks {
        if normalized.contains(needle) {
            return Some(reason.to_string());
        }
    }

    if ['|', '>', '<', ';']
        .iter()
        .any(|ch| normalized.contains(*ch))
        || normalized.contains("&&")
        || normalized.contains("||")
    {
        return Some("uses shell composition or redirection".to_string());
    }

    let readonly_prefixes = [
        "cat ",
        "type ",
        "get-content ",
        "ls",
        "dir",
        "pwd",
        "echo ",
        "rg ",
        "findstr ",
        "where ",
        "which ",
        "git status",
        "git diff",
        "cargo test",
        "cargo check",
        "cargo fmt",
    ];
    if readonly_prefixes
        .iter()
        .any(|prefix| normalized == *prefix || normalized.starts_with(prefix))
    {
        None
    } else {
        Some("shell command is not classified as read-only".to_string())
    }
}

fn classify_tool_risk(call: &ToolCall) -> Option<String> {
    match call.name.as_str() {
        "echo" | "upper" | "pwd" => None,
        other => {
            let normalized = other.to_ascii_lowercase();
            if ["write", "delete", "create", "exec", "run", "apply"]
                .iter()
                .any(|token| normalized.contains(token))
            {
                Some("tool name suggests side effects".to_string())
            } else {
                Some("tool is not in the read-only allowlist".to_string())
            }
        }
    }
}

fn classify_path_risk(op: &str, path: &str) -> Option<String> {
    let target = Path::new(path);
    if target.is_absolute() {
        return Some(format!("{op} targets an absolute path"));
    }
    if target
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Some(format!("{op} escapes the working tree with '..'"));
    }
    None
}

fn render_tool_summary(call: &ToolCall) -> String {
    match &call.args {
        ToolArgs::None => call.name.clone(),
        ToolArgs::Inline(args) => format!("{} {}", call.name, args.join(" ")),
        ToolArgs::Kv(pairs) => {
            let tail = pairs
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(" ");
            format!("{} {}", call.name, tail)
        }
    }
}

fn format_risky_actions_prompt(actions: &[RiskyAction]) -> String {
    actions
        .iter()
        .map(|action| {
            format!(
                "- line {}: {}\n  reason: {}",
                action.line, action.summary, action.reason
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn read_source(path: Option<&str>) -> Result<String, Box<dyn std::error::Error>> {
    if let Some(path) = path {
        Ok(fs::read_to_string(path)?)
    } else {
        let mut buffer = String::new();
        io::stdin().read_to_string(&mut buffer)?;
        if buffer.is_empty() {
            Err("expected AIX input from stdin or a file path".into())
        } else {
            Ok(buffer)
        }
    }
}

fn next_value(
    args: &[String],
    index: &mut usize,
    flag: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}").into())
}

fn read_optional_file(path: Option<&str>) -> Result<String, Box<dyn std::error::Error>> {
    match path {
        Some(path) => Ok(fs::read_to_string(path)?),
        None => Ok(String::new()),
    }
}

fn cli_or_env(
    cli_value: Option<String>,
    env_key: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    match cli_value {
        Some(value) => Ok(value),
        None => env::var(env_key).map_err(|_| {
            format!("missing {env_key}; pass the flag or set the environment variable").into()
        }),
    }
}

fn write_text_file(path: &Path, text: &str) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, text)?;
    Ok(())
}

fn attempt_raw_path(out_path: &Path, attempt: usize) -> PathBuf {
    sibling_with_suffix(out_path, &format!(".attempt{attempt}.raw.txt"))
}

fn attempt_extracted_path(out_path: &Path, attempt: usize) -> PathBuf {
    sibling_with_suffix(out_path, &format!(".attempt{attempt}.aix"))
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("response.aix");
    parent.join(format!("{file_name}{suffix}"))
}

fn validate_remote_candidate(
    source: &str,
    options: &ValidationOptions,
) -> Result<(), (String, String)> {
    let program = parse_program(source).map_err(|err| ("parse".to_string(), err.to_string()))?;
    validate_program(&program, options).map_err(|err| ("validation".to_string(), err.to_string()))
}

fn print_attempt_token_stats(attempt: &AttemptReport) {
    println!("{}", render_attempt_token_stats(attempt));
}

fn render_attempt_token_stats(attempt: &AttemptReport) -> String {
    match attempt.token_source.as_str() {
        "api" => format!(
            "ATTEMPT {} TOKENS request={} response={} total={} source=api",
            attempt.attempt, attempt.request_tokens, attempt.response_tokens, attempt.total_tokens
        ),
        "estimated" => format!(
            "ATTEMPT {} TOKENS request~={} response~={} total~={} source=estimated",
            attempt.attempt, attempt.request_tokens, attempt.response_tokens, attempt.total_tokens
        ),
        _ => format!(
            "ATTEMPT {} TOKENS unavailable latency_ms={} source={}",
            attempt.attempt, attempt.latency_ms, attempt.token_source
        ),
    }
}

fn last_user_message(messages: &[RemoteChatMessage]) -> Option<&str> {
    messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map(|message| message.content.as_str())
}

fn replace_last_user_message(
    messages: &[RemoteChatMessage],
    new_content: String,
) -> Result<Vec<RemoteChatMessage>, Box<dyn std::error::Error>> {
    let mut updated = messages.to_vec();
    let Some(message) = updated
        .iter_mut()
        .rev()
        .find(|message| message.role == "user")
    else {
        return Err("remote message list does not contain a user message".into());
    };
    message.content = new_content;
    Ok(updated)
}

fn run_remote_execution(
    config: &RemoteRequestConfig,
    repair_context_prompt: &str,
    validation_options: &ValidationOptions,
    out_path: &Path,
    max_retries: usize,
    repair_prompt_renderer: fn(&str, &str, &str) -> String,
) -> Result<RemoteExecutionReport, Box<dyn std::error::Error>> {
    let mut current_messages = config.messages.clone();
    let total_attempts = max_retries + 1;
    let mut attempts = Vec::new();
    let mut final_output_path = None;
    let mut final_failure_category = None;
    let mut final_failure_message = None;

    for attempt in 1..=total_attempts {
        let started = Instant::now();
        let mut attempt_config = config.clone();
        attempt_config.messages = current_messages.clone();

        match call_remote_model(&attempt_config) {
            Ok(remote_result) => {
                let latency_ms = started.elapsed().as_millis();
                let response_text = remote_result.content.clone();
                let raw_attempt_path = attempt_raw_path(out_path, attempt);
                write_text_file(&raw_attempt_path, &response_text)?;

                let candidate = extract_aix_candidate(&response_text)
                    .unwrap_or_else(|| response_text.trim().to_string());
                let extracted_attempt_path = attempt_extracted_path(out_path, attempt);
                write_text_file(&extracted_attempt_path, &candidate)?;

                let (request_tokens, response_tokens, total_tokens, token_source) =
                    token_metrics(&remote_result);

                match validate_remote_candidate(&candidate, validation_options) {
                    Ok(()) => {
                        write_text_file(out_path, &candidate)?;
                        attempts.push(AttemptReport {
                            attempt,
                            success: true,
                            failure_category: None,
                            failure_message: None,
                            latency_ms,
                            request_tokens,
                            response_tokens,
                            total_tokens,
                            token_source,
                            raw_response_path: Some(raw_attempt_path.display().to_string()),
                            extracted_aix_path: Some(extracted_attempt_path.display().to_string()),
                        });
                        final_output_path = Some(out_path.display().to_string());
                        break;
                    }
                    Err((category, message)) => {
                        attempts.push(AttemptReport {
                            attempt,
                            success: false,
                            failure_category: Some(category.clone()),
                            failure_message: Some(message.clone()),
                            latency_ms,
                            request_tokens,
                            response_tokens,
                            total_tokens,
                            token_source,
                            raw_response_path: Some(raw_attempt_path.display().to_string()),
                            extracted_aix_path: Some(extracted_attempt_path.display().to_string()),
                        });
                        final_failure_category = Some(category);
                        final_failure_message = Some(message.clone());

                        if attempt == total_attempts {
                            break;
                        }

                        current_messages = replace_last_user_message(
                            &config.messages,
                            repair_prompt_renderer(repair_context_prompt, &response_text, &message),
                        )?;
                    }
                }
            }
            Err(err) => {
                let latency_ms = started.elapsed().as_millis();
                let (category, message) = classify_remote_error(&err);
                attempts.push(AttemptReport {
                    attempt,
                    success: false,
                    failure_category: Some(category.clone()),
                    failure_message: Some(message.clone()),
                    latency_ms,
                    request_tokens: 0,
                    response_tokens: 0,
                    total_tokens: 0,
                    token_source: "unavailable".to_string(),
                    raw_response_path: None,
                    extracted_aix_path: None,
                });
                final_failure_category = Some(category);
                final_failure_message = Some(message);

                if attempt == total_attempts {
                    break;
                }
            }
        }
    }

    let total_latency_ms = attempts.iter().map(|attempt| attempt.latency_ms).sum();
    let total_request_tokens = attempts.iter().map(|attempt| attempt.request_tokens).sum();
    let total_response_tokens = attempts.iter().map(|attempt| attempt.response_tokens).sum();
    let total_tokens = attempts.iter().map(|attempt| attempt.total_tokens).sum();

    Ok(RemoteExecutionReport {
        model: config.model.clone(),
        success: final_output_path.is_some(),
        attempts_used: attempts.len(),
        attempts,
        total_latency_ms,
        total_request_tokens,
        total_response_tokens,
        total_tokens,
        final_output_path,
        final_failure_category,
        final_failure_message,
    })
}

fn classify_remote_error(err: &dyn std::error::Error) -> (String, String) {
    let message = err.to_string();
    let category = if message.contains("remote request failed")
        || message.contains("failed to build HTTP client")
    {
        "transport"
    } else if message.contains("remote API returned HTTP") {
        "api"
    } else if message.contains("remote response") {
        "response"
    } else {
        "remote"
    };

    (category.to_string(), message)
}

fn token_metrics(result: &RemoteCallResult) -> (u64, u64, u64, String) {
    match &result.usage {
        Some(usage) => (
            usage
                .prompt_tokens
                .unwrap_or(result.prompt_estimated_tokens as u64),
            usage
                .completion_tokens
                .unwrap_or(result.completion_estimated_tokens as u64),
            usage.total_tokens.unwrap_or(
                result.prompt_estimated_tokens as u64 + result.completion_estimated_tokens as u64,
            ),
            "api".to_string(),
        ),
        None => (
            result.prompt_estimated_tokens as u64,
            result.completion_estimated_tokens as u64,
            (result.prompt_estimated_tokens + result.completion_estimated_tokens) as u64,
            "estimated".to_string(),
        ),
    }
}

fn load_models_file(path: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let content = fs::read_to_string(path)?;
    let models = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect::<Vec<_>>();
    Ok(models)
}

fn sanitize_path_component(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut last_was_dash = false;

    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            output.push(ch);
            last_was_dash = false;
        } else if !last_was_dash {
            output.push('-');
            last_was_dash = true;
        }
    }

    let trimmed = output.trim_matches('-');
    if trimmed.is_empty() {
        "model".to_string()
    } else {
        trimmed.to_string()
    }
}

fn build_model_summaries(models: &[String], runs: &[EvalRunRecord]) -> Vec<ModelEvalSummary> {
    let mut summaries = Vec::new();

    for model in models {
        let model_runs = runs
            .iter()
            .filter(|run| run.model == *model)
            .collect::<Vec<_>>();
        let runs_total = model_runs.len();
        let runs_succeeded = model_runs.iter().filter(|run| run.success).count();
        let runs_failed = runs_total.saturating_sub(runs_succeeded);
        let first_try_successes = model_runs
            .iter()
            .filter(|run| run.success && run.attempts_used == 1)
            .count();
        let retry_successes = model_runs
            .iter()
            .filter(|run| run.success && run.attempts_used > 1)
            .count();
        let avg_attempts_per_run = average_usize(
            &model_runs
                .iter()
                .map(|run| run.attempts_used)
                .collect::<Vec<_>>(),
        );
        let avg_latency_ms_per_run = average_u128(
            &model_runs
                .iter()
                .map(|run| run.total_latency_ms)
                .collect::<Vec<_>>(),
        );
        let total_request_tokens = model_runs.iter().map(|run| run.total_request_tokens).sum();
        let total_response_tokens = model_runs.iter().map(|run| run.total_response_tokens).sum();
        let total_tokens = model_runs.iter().map(|run| run.total_tokens).sum();
        let avg_total_tokens_per_run = if runs_total == 0 {
            0.0
        } else {
            total_tokens as f64 / runs_total as f64
        };

        let mut failure_categories = BTreeMap::new();
        for run in model_runs.iter().filter(|run| !run.success) {
            if let Some(category) = &run.final_failure_category {
                *failure_categories.entry(category.clone()).or_insert(0) += 1;
            }
        }

        summaries.push(ModelEvalSummary {
            model: model.clone(),
            runs_total,
            runs_succeeded,
            runs_failed,
            first_try_successes,
            retry_successes,
            success_rate: ratio(runs_succeeded, runs_total),
            first_try_success_rate: ratio(first_try_successes, runs_total),
            avg_attempts_per_run,
            avg_latency_ms_per_run,
            total_request_tokens,
            total_response_tokens,
            total_tokens,
            avg_total_tokens_per_run,
            failure_categories,
        });
    }

    summaries
}

fn write_eval_report(
    out_dir: &Path,
    report: &EvalReport,
) -> Result<(), Box<dyn std::error::Error>> {
    let json_path = out_dir.join("summary.json");
    let markdown_path = out_dir.join("summary.md");
    write_text_file(&json_path, &serde_json::to_string_pretty(report)?)?;
    write_text_file(&markdown_path, &render_eval_markdown(report))?;
    Ok(())
}

fn render_eval_markdown(report: &EvalReport) -> String {
    let mut output = String::new();
    output.push_str("# AIX Eval Report\n\n");
    output.push_str(&format!(
        "- Generated At: `{}`\n- Task Source: `{}`\n- Repeats: `{}`\n- Max Retries: `{}`\n\n",
        report.generated_at_unix_secs, report.task_source, report.repeats, report.max_retries
    ));
    output.push_str(
        "| Model | Success Rate | First Try Rate | Retry Successes | Avg Attempts | Avg Tokens | Avg Latency ms |\n",
    );
    output.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for summary in &report.models {
        output.push_str(&format!(
            "| {} | {:.1}% | {:.1}% | {} | {:.2} | {:.1} | {:.1} |\n",
            summary.model,
            summary.success_rate * 100.0,
            summary.first_try_success_rate * 100.0,
            summary.retry_successes,
            summary.avg_attempts_per_run,
            summary.avg_total_tokens_per_run,
            summary.avg_latency_ms_per_run
        ));
    }

    output.push_str("\n## Failure Categories\n\n");
    for summary in &report.models {
        output.push_str(&format!("### {}\n", summary.model));
        if summary.failure_categories.is_empty() {
            output.push_str("- none\n");
        } else {
            for (category, count) in &summary.failure_categories {
                output.push_str(&format!("- {}: {}\n", category, count));
            }
        }
        output.push('\n');
    }

    output
}

fn average_usize(values: &[usize]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<usize>() as f64 / values.len() as f64
    }
}

fn average_u128(values: &[u128]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<u128>() as f64 / values.len() as f64
    }
}

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_model_clarification_request() {
        let program = parse_program(
            "\
!v 1
!h need input
!e E_CLARIFY Which package name should be used?
",
        )
        .expect("program should parse");

        let request =
            extract_clarification_request(&program).expect("clarification request should exist");
        assert_eq!(request.line, 3);
        assert_eq!(request.message, "Which package name should be used?");
    }

    #[test]
    fn marks_non_readonly_shell_command_as_risky() {
        let program = parse_program(
            "\
!v 1
!x cargo run
!s done
",
        )
        .expect("program should parse");

        let actions = collect_risky_actions(&program);
        assert_eq!(actions.len(), 1);
        assert!(actions[0].summary.contains("!x cargo run"));
        assert!(actions[0].reason.contains("arbitrary program code"));
    }
}
