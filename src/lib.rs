use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

mod remote;

pub use remote::{
    DEFAULT_DIALOGUE_SYSTEM_PROMPT, DEFAULT_REMOTE_SYSTEM_PROMPT, RemoteApiUsage, RemoteCallResult,
    RemoteChatMessage, RemoteError, RemotePromptInput, RemoteRequestConfig, call_remote_model,
    extract_aix_candidate, format_remote_token_stats, render_dialogue_repair_user_prompt,
    render_dialogue_user_prompt, render_remote_user_prompt, render_repair_user_prompt,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub statements: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    Version(LineText),
    Human(LineText),
    Write(FileBlock),
    Append(FileBlock),
    Read(LineText),
    Exec(LineText),
    Tool(ToolCall),
    Context(LineText),
    Log(LineText),
    Error(ErrorReport),
    Summary(LineText),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseProgram {
    pub statements: Vec<ResponseStatement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseStatement {
    Version(LineText),
    Human(LineText),
    Write(LineText),
    Append(LineText),
    Read(FileBlock),
    Context(FileBlock),
    Exec(MetaBlock),
    Tool(MetaBlock),
    Log(LineText),
    Question(LineText),
    User(LineText),
    Error(ErrorReport),
    Summary(LineText),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineText {
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlock {
    pub line: usize,
    pub path: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaBlock {
    pub line: usize,
    pub target: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub line: usize,
    pub name: String,
    pub args: ToolArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolArgs {
    None,
    Inline(Vec<String>),
    Kv(Vec<(String, String)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorReport {
    pub line: usize,
    pub code: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogueTurnResult {
    pub response: ResponseProgram,
    pub saw_observation_request: bool,
    pub saw_model_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Version,
    Human,
    FileWrite,
    FileAppend,
    FileRead,
    Exec,
    Tool,
    Context,
    Log,
    Summary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub line: usize,
    pub kind: EventKind,
    pub detail: String,
}

impl Event {
    pub fn render(&self) -> String {
        let label = match self.kind {
            EventKind::Version => "V",
            EventKind::Human => "H",
            EventKind::FileWrite => "W",
            EventKind::FileAppend => "A",
            EventKind::FileRead => "R",
            EventKind::Exec => "X",
            EventKind::Tool => "T",
            EventKind::Context => "C",
            EventKind::Log => "L",
            EventKind::Summary => "S",
        };
        format!("[{label}:{line}] {}", self.detail, line = self.line)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "parse error at line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "execution error at line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ExecError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationOptions {
    pub require_version: bool,
    pub allow_unknown_tools: bool,
}

impl Default for ValidationOptions {
    fn default() -> Self {
        Self {
            require_version: false,
            allow_unknown_tools: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "validation error at line {}: {}",
            self.line, self.message
        )
    }
}

impl std::error::Error for ValidationError {}

impl Statement {
    pub fn line(&self) -> usize {
        match self {
            Statement::Version(node)
            | Statement::Human(node)
            | Statement::Read(node)
            | Statement::Exec(node)
            | Statement::Context(node)
            | Statement::Log(node)
            | Statement::Summary(node) => node.line,
            Statement::Write(node) | Statement::Append(node) => node.line,
            Statement::Tool(node) => node.line,
            Statement::Error(node) => node.line,
        }
    }
}

impl ResponseProgram {
    pub fn render(&self) -> String {
        self.statements
            .iter()
            .map(ResponseStatement::render)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl ResponseStatement {
    pub fn render(&self) -> String {
        match self {
            ResponseStatement::Version(node) => render_inline_statement('@', "v", &node.text),
            ResponseStatement::Human(node) => render_text_statement('@', "h", &node.text),
            ResponseStatement::Write(node) => render_text_statement('@', "w", &node.text),
            ResponseStatement::Append(node) => render_text_statement('@', "a", &node.text),
            ResponseStatement::Read(block) => {
                render_raw_block_statement('@', "r", &block.path, &block.body)
            }
            ResponseStatement::Context(block) => {
                render_raw_block_statement('@', "c", &block.path, &block.body)
            }
            ResponseStatement::Exec(block) => render_meta_block_statement('@', "x", block),
            ResponseStatement::Tool(block) => render_meta_block_statement('@', "t", block),
            ResponseStatement::Log(node) => render_text_statement('@', "l", &node.text),
            ResponseStatement::Question(node) => render_text_statement('@', "q", &node.text),
            ResponseStatement::User(node) => render_text_statement('@', "u", &node.text),
            ResponseStatement::Error(node) => render_error_statement('@', node),
            ResponseStatement::Summary(node) => render_text_statement('@', "s", &node.text),
        }
    }
}

pub fn parse_program(source: &str) -> Result<Program, ParseError> {
    let statements = parse_statements(source, '!', "!.", "!..", parse_statement)?;
    Ok(Program { statements })
}

pub fn parse_response_program(source: &str) -> Result<ResponseProgram, ParseError> {
    let statements = parse_statements(source, '@', "@.", "@..", parse_response_statement)?;
    Ok(ResponseProgram { statements })
}

fn parse_statements<T>(
    source: &str,
    prefix: char,
    block_end: &str,
    escaped_end: &str,
    parse_statement_fn: fn(&str, Option<String>, usize) -> Result<T, ParseError>,
) -> Result<Vec<T>, ParseError> {
    let lines: Vec<&str> = source.lines().collect();
    let mut statements = Vec::new();
    let mut index = 0usize;

    while index < lines.len() {
        let line_no = index + 1;
        let line = lines[index];

        if line.trim().is_empty() {
            index += 1;
            continue;
        }

        if !line.starts_with(prefix) {
            return Err(ParseError {
                line: line_no,
                message: "plain text is only allowed inside a block".to_string(),
            });
        }

        let trimmed = line.trim_end();
        if trimmed == block_end {
            return Err(ParseError {
                line: line_no,
                message: "unexpected block terminator".to_string(),
            });
        }

        let is_block = trimmed.ends_with(':');
        let header = if is_block {
            &trimmed[..trimmed.len() - 1]
        } else {
            trimmed
        };

        let block = if is_block {
            index += 1;
            let mut body_lines = Vec::new();
            let mut closed = false;

            while index < lines.len() {
                let candidate = lines[index].trim_end();
                if candidate == block_end {
                    closed = true;
                    break;
                }
                if candidate == escaped_end {
                    body_lines.push(block_end.to_string());
                } else {
                    body_lines.push(lines[index].to_string());
                }
                index += 1;
            }

            if !closed {
                return Err(ParseError {
                    line: line_no,
                    message: "unterminated block".to_string(),
                });
            }

            Some(body_lines.join("\n"))
        } else {
            None
        };

        let statement = parse_statement_fn(header, block, line_no)?;
        statements.push(statement);

        index += 1;
    }

    Ok(statements)
}

pub fn validate_program(
    program: &Program,
    options: &ValidationOptions,
) -> Result<(), ValidationError> {
    let mut saw_version = false;

    for statement in &program.statements {
        match statement {
            Statement::Version(node) => {
                saw_version = true;
                if node.text != "1" {
                    return Err(ValidationError {
                        line: node.line,
                        message: format!("unsupported AIX version '{}'", node.text),
                    });
                }
            }
            Statement::Tool(node) => {
                if !options.allow_unknown_tools && !is_builtin_tool(&node.name) {
                    return Err(ValidationError {
                        line: node.line,
                        message: format!("unknown tool '{}'", node.name),
                    });
                }
            }
            _ => {}
        }
    }

    if options.require_version && !saw_version {
        return Err(ValidationError {
            line: 1,
            message: "missing !v version header".to_string(),
        });
    }

    Ok(())
}

fn parse_statement(
    header: &str,
    block: Option<String>,
    line: usize,
) -> Result<Statement, ParseError> {
    let Some(stripped) = header.strip_prefix('!') else {
        return Err(ParseError {
            line,
            message: "statement must start with '!'".to_string(),
        });
    };

    let stripped = stripped.trim_start();
    if stripped.is_empty() {
        return Err(ParseError {
            line,
            message: "missing command opcode".to_string(),
        });
    }

    let (op, arg) = split_once_ws(stripped);

    match op {
        "v" => {
            if block.is_some() {
                return Err(ParseError {
                    line,
                    message: "version command does not accept a block".to_string(),
                });
            }
            let value = required_arg(line, arg, "version requires a value")?;
            Ok(Statement::Version(LineText { line, text: value }))
        }
        "h" => Ok(Statement::Human(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "human message")?,
        })),
        "w" => {
            let path = required_arg(line, arg, "write requires a path")?;
            let body = block.ok_or(ParseError {
                line,
                message: "write requires a block payload".to_string(),
            })?;
            Ok(Statement::Write(FileBlock { line, path, body }))
        }
        "a" => {
            let path = required_arg(line, arg, "append requires a path")?;
            let body = block.ok_or(ParseError {
                line,
                message: "append requires a block payload".to_string(),
            })?;
            Ok(Statement::Append(FileBlock { line, path, body }))
        }
        "r" => {
            if block.is_some() {
                return Err(ParseError {
                    line,
                    message: "read does not accept a block".to_string(),
                });
            }
            let path = required_arg(line, arg, "read requires a path")?;
            Ok(Statement::Read(LineText { line, text: path }))
        }
        "x" => {
            let text = match (arg, block) {
                (Some(_), Some(_)) => {
                    return Err(ParseError {
                        line,
                        message: "exec accepts either inline command text or a block, not both"
                            .to_string(),
                    });
                }
                (Some(text), None) => text,
                (None, Some(text)) => text,
                (None, None) => {
                    return Err(ParseError {
                        line,
                        message: "exec requires command text or a script block".to_string(),
                    });
                }
            };
            Ok(Statement::Exec(LineText { line, text }))
        }
        "t" => {
            if let Some(body) = block {
                let raw_name = required_arg(line, arg, "tool block requires a tool name")?;
                let name = single_atom_arg(line, raw_name, "tool block accepts only a tool name")?;
                let args = parse_tool_block(line, &body)?;
                Ok(Statement::Tool(ToolCall { line, name, args }))
            } else {
                let raw = required_arg(line, arg, "tool requires a name")?;
                let atoms: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
                let Some((name, rest)) = atoms.split_first() else {
                    return Err(ParseError {
                        line,
                        message: "tool requires a name".to_string(),
                    });
                };
                let args = if rest.is_empty() {
                    ToolArgs::None
                } else {
                    ToolArgs::Inline(rest.to_vec())
                };
                Ok(Statement::Tool(ToolCall {
                    line,
                    name: name.clone(),
                    args,
                }))
            }
        }
        "c" => {
            if block.is_some() {
                return Err(ParseError {
                    line,
                    message: "context reference does not accept a block".to_string(),
                });
            }
            let reference = required_arg(line, arg, "context reference requires a value")?;
            Ok(Statement::Context(LineText {
                line,
                text: reference,
            }))
        }
        "l" => Ok(Statement::Log(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "log")?,
        })),
        "e" => {
            if let Some(body) = block {
                let code = match arg {
                    Some(value) => Some(single_atom_arg(
                        line,
                        value,
                        "error block accepts only an error code",
                    )?),
                    None => None,
                };
                Ok(Statement::Error(ErrorReport {
                    line,
                    code,
                    message: body,
                }))
            } else {
                let raw = required_arg(line, arg, "error requires a message")?;
                Ok(Statement::Error(parse_error_inline(line, &raw)))
            }
        }
        "s" => Ok(Statement::Summary(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "summary")?,
        })),
        other => Err(ParseError {
            line,
            message: format!("unknown command '{other}'"),
        }),
    }
}

fn parse_response_statement(
    header: &str,
    block: Option<String>,
    line: usize,
) -> Result<ResponseStatement, ParseError> {
    let Some(stripped) = header.strip_prefix('@') else {
        return Err(ParseError {
            line,
            message: "statement must start with '@'".to_string(),
        });
    };

    let stripped = stripped.trim_start();
    if stripped.is_empty() {
        return Err(ParseError {
            line,
            message: "missing command opcode".to_string(),
        });
    }

    let (op, arg) = split_once_ws(stripped);

    match op {
        "v" => {
            if block.is_some() {
                return Err(ParseError {
                    line,
                    message: "version command does not accept a block".to_string(),
                });
            }
            let value = required_arg(line, arg, "version requires a value")?;
            Ok(ResponseStatement::Version(LineText { line, text: value }))
        }
        "h" => Ok(ResponseStatement::Human(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "human message")?,
        })),
        "w" => Ok(ResponseStatement::Write(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "write acknowledgement")?,
        })),
        "a" => Ok(ResponseStatement::Append(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "append acknowledgement")?,
        })),
        "r" => {
            let path = required_arg(line, arg, "response read requires a path")?;
            let body = block.ok_or(ParseError {
                line,
                message: "response read requires a block payload".to_string(),
            })?;
            Ok(ResponseStatement::Read(FileBlock { line, path, body }))
        }
        "c" => {
            let reference = required_arg(line, arg, "response context requires a ref")?;
            let body = block.ok_or(ParseError {
                line,
                message: "response context requires a block payload".to_string(),
            })?;
            Ok(ResponseStatement::Context(FileBlock {
                line,
                path: reference,
                body,
            }))
        }
        "x" => {
            let target = required_arg(line, arg, "response exec requires a target")?;
            let body = block.ok_or(ParseError {
                line,
                message: "response exec requires a key=value block".to_string(),
            })?;
            Ok(ResponseStatement::Exec(MetaBlock {
                line,
                target,
                fields: parse_key_value_pairs(line, &body)?,
            }))
        }
        "t" => {
            let target = required_arg(line, arg, "response tool requires a target")?;
            let body = block.ok_or(ParseError {
                line,
                message: "response tool requires a key=value block".to_string(),
            })?;
            Ok(ResponseStatement::Tool(MetaBlock {
                line,
                target,
                fields: parse_key_value_pairs(line, &body)?,
            }))
        }
        "l" => Ok(ResponseStatement::Log(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "log")?,
        })),
        "q" => Ok(ResponseStatement::Question(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "question")?,
        })),
        "u" => Ok(ResponseStatement::User(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "user clarification")?,
        })),
        "e" => {
            if let Some(body) = block {
                let code = match arg {
                    Some(value) => Some(single_atom_arg(
                        line,
                        value,
                        "error block accepts only an error code",
                    )?),
                    None => None,
                };
                Ok(ResponseStatement::Error(ErrorReport {
                    line,
                    code,
                    message: body,
                }))
            } else {
                let raw = required_arg(line, arg, "error requires a message")?;
                Ok(ResponseStatement::Error(parse_error_inline(line, &raw)))
            }
        }
        "s" => Ok(ResponseStatement::Summary(LineText {
            line,
            text: inline_or_block_text(line, arg, block, "summary")?,
        })),
        other => Err(ParseError {
            line,
            message: format!("unknown command '{other}'"),
        }),
    }
}

fn split_once_ws(input: &str) -> (&str, Option<String>) {
    let trimmed = input.trim();
    if let Some(idx) = trimmed.find(char::is_whitespace) {
        let op = &trimmed[..idx];
        let arg = trimmed[idx..].trim_start();
        if arg.is_empty() {
            (op, None)
        } else {
            (op, Some(arg.to_string()))
        }
    } else {
        (trimmed, None)
    }
}

fn required_arg(line: usize, arg: Option<String>, message: &str) -> Result<String, ParseError> {
    match arg {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(ParseError {
            line,
            message: message.to_string(),
        }),
    }
}

fn inline_or_block_text(
    line: usize,
    arg: Option<String>,
    block: Option<String>,
    command_name: &str,
) -> Result<String, ParseError> {
    match (arg, block) {
        (Some(_), Some(_)) => Err(ParseError {
            line,
            message: format!("{command_name} accepts inline text or a block, not both"),
        }),
        (Some(text), None) => Ok(text),
        (None, Some(body)) => Ok(body),
        (None, None) => Ok(String::new()),
    }
}

fn single_atom_arg(line: usize, value: String, message: &str) -> Result<String, ParseError> {
    if value.split_whitespace().count() == 1 {
        Ok(value)
    } else {
        Err(ParseError {
            line,
            message: message.to_string(),
        })
    }
}

fn parse_tool_block(line: usize, body: &str) -> Result<ToolArgs, ParseError> {
    let pairs = parse_key_value_pairs(line, body)?;
    if pairs.is_empty() {
        Ok(ToolArgs::None)
    } else {
        Ok(ToolArgs::Kv(pairs))
    }
}

fn parse_key_value_pairs(line: usize, body: &str) -> Result<Vec<(String, String)>, ParseError> {
    let mut pairs = Vec::new();
    for raw_line in body.lines() {
        if raw_line.trim().is_empty() {
            continue;
        }
        let Some(eq_index) = raw_line.find('=') else {
            return Err(ParseError {
                line,
                message: format!("tool block line must be key=value: '{raw_line}'"),
            });
        };
        let key = raw_line[..eq_index].trim();
        if key.is_empty() {
            return Err(ParseError {
                line,
                message: "tool block key cannot be empty".to_string(),
            });
        }
        let value = raw_line[eq_index + 1..].to_string();
        pairs.push((key.to_string(), value));
    }
    Ok(pairs)
}

fn parse_error_inline(line: usize, raw: &str) -> ErrorReport {
    let mut parts = raw.split_whitespace();
    let first = parts.next().unwrap_or_default();
    let rest = parts.collect::<Vec<_>>().join(" ");
    if rest.is_empty() {
        ErrorReport {
            line,
            code: None,
            message: first.to_string(),
        }
    } else {
        ErrorReport {
            line,
            code: Some(first.to_string()),
            message: rest,
        }
    }
}

fn render_inline_statement(prefix: char, op: &str, text: &str) -> String {
    if text.is_empty() {
        format!("{prefix}{op}")
    } else {
        format!("{prefix}{op} {text}")
    }
}

fn render_text_statement(prefix: char, op: &str, text: &str) -> String {
    if text.contains('\n') {
        render_block_statement(prefix, op, None, text)
    } else {
        render_inline_statement(prefix, op, text)
    }
}

fn render_raw_block_statement(prefix: char, op: &str, arg: &str, body: &str) -> String {
    render_block_statement(prefix, op, Some(arg), body)
}

fn render_meta_block_statement(prefix: char, op: &str, block: &MetaBlock) -> String {
    let body = block
        .fields
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n");
    render_block_statement(prefix, op, Some(&block.target), &body)
}

fn render_error_statement(prefix: char, report: &ErrorReport) -> String {
    let head = report.code.as_deref();
    if report.message.contains('\n') {
        render_block_statement(prefix, "e", head, &report.message)
    } else {
        let mut text = String::new();
        if let Some(code) = head {
            text.push_str(code);
            if !report.message.is_empty() {
                text.push(' ');
            }
        }
        text.push_str(&report.message);
        render_inline_statement(prefix, "e", &text)
    }
}

fn render_block_statement(prefix: char, op: &str, arg: Option<&str>, body: &str) -> String {
    let mut output = String::new();
    output.push(prefix);
    output.push_str(op);
    if let Some(arg) = arg {
        if !arg.is_empty() {
            output.push(' ');
            output.push_str(arg);
        }
    }
    output.push(':');
    output.push('\n');
    for line in body.lines() {
        let trimmed = line.trim_end();
        if trimmed == format!("{prefix}.") {
            output.push(prefix);
            output.push_str("..\n");
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }
    if body.is_empty() {
        output.push('\n');
    }
    output.push(prefix);
    output.push('.');
    output
}

#[derive(Debug)]
pub struct Runtime {
    cwd: PathBuf,
    pub context: HashMap<String, String>,
    pub events: Vec<Event>,
}

impl Runtime {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            context: HashMap::new(),
            events: Vec::new(),
        }
    }

    pub fn run(&mut self, program: &Program) -> Result<&[Event], ExecError> {
        for statement in &program.statements {
            self.execute(statement)?;
        }
        Ok(&self.events)
    }

    pub fn run_dialogue_turn(&mut self, program: &Program) -> DialogueTurnResult {
        let mut statements = vec![ResponseStatement::Version(LineText {
            line: 1,
            text: "1".to_string(),
        })];
        let mut read_cache: HashMap<String, ()> = HashMap::new();
        let mut context_cache: HashMap<String, ()> = HashMap::new();
        let mut saw_observation_request = false;
        let mut saw_model_error = false;
        let mut summary_text: Option<String> = None;

        for statement in &program.statements {
            match statement {
                Statement::Version(_) | Statement::Human(_) | Statement::Log(_) => {}
                Statement::Summary(node) => {
                    summary_text = Some(node.text.clone());
                }
                Statement::Write(node) => match self.dialogue_write(node) {
                    Ok(response) => {
                        statements.push(response);
                        read_cache.clear();
                        context_cache.clear();
                    }
                    Err(response) => {
                        statements.push(response);
                        break;
                    }
                },
                Statement::Append(node) => match self.dialogue_append(node) {
                    Ok(response) => {
                        statements.push(response);
                        read_cache.clear();
                        context_cache.clear();
                    }
                    Err(response) => {
                        statements.push(response);
                        break;
                    }
                },
                Statement::Read(node) => {
                    saw_observation_request = true;
                    let signature = format!("r|{}", self.resolve_path(&node.text).display());
                    if read_cache.contains_key(&signature) {
                        statements.push(ResponseStatement::Log(LineText {
                            line: node.line,
                            text: format!("dedupe hit {signature}"),
                        }));
                        continue;
                    }
                    match self.dialogue_read(node) {
                        Ok(response) => {
                            read_cache.insert(signature, ());
                            context_cache.clear();
                            statements.push(response);
                        }
                        Err(response) => {
                            statements.push(response);
                            break;
                        }
                    }
                }
                Statement::Exec(node) => {
                    saw_observation_request = true;
                    let (responses, is_error) = self.dialogue_exec(node);
                    context_cache.clear();
                    statements.extend(responses);
                    if is_error {
                        break;
                    }
                }
                Statement::Tool(node) => {
                    saw_observation_request = true;
                    let (responses, is_error) = self.dialogue_tool(node);
                    context_cache.clear();
                    statements.extend(responses);
                    if is_error {
                        break;
                    }
                }
                Statement::Context(node) => {
                    saw_observation_request = true;
                    let signature = format!("c|{}", node.text);
                    if context_cache.contains_key(&signature) {
                        statements.push(ResponseStatement::Log(LineText {
                            line: node.line,
                            text: format!("dedupe hit {signature}"),
                        }));
                        continue;
                    }
                    match self.dialogue_context(node) {
                        Ok(response) => {
                            context_cache.insert(signature, ());
                            statements.push(response);
                        }
                        Err(response) => {
                            statements.push(response);
                            break;
                        }
                    }
                }
                Statement::Error(node) => {
                    saw_model_error = true;
                    statements.push(ResponseStatement::Error(node.clone()));
                    break;
                }
            }
        }

        statements.push(ResponseStatement::Summary(LineText {
            line: 1,
            text: summary_text.unwrap_or_else(|| "turn complete".to_string()),
        }));

        DialogueTurnResult {
            response: ResponseProgram { statements },
            saw_observation_request,
            saw_model_error,
        }
    }

    fn execute(&mut self, statement: &Statement) -> Result<(), ExecError> {
        match statement {
            Statement::Version(node) => {
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Version,
                    detail: format!("AIX v{}", node.text),
                });
            }
            Statement::Human(node) => {
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Human,
                    detail: node.text.clone(),
                });
            }
            Statement::Write(node) => {
                let path = self.resolve_path(&node.path);
                ensure_parent_dir(&path, node.line)?;
                fs::write(&path, &node.body).map_err(|err| ExecError {
                    line: node.line,
                    message: format!("failed to write '{}': {err}", path.display()),
                })?;
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::FileWrite,
                    detail: format!("wrote {}", path.display()),
                });
            }
            Statement::Append(node) => {
                let path = self.resolve_path(&node.path);
                ensure_parent_dir(&path, node.line)?;
                let mut file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map_err(|err| ExecError {
                        line: node.line,
                        message: format!("failed to open '{}' for append: {err}", path.display()),
                    })?;
                file.write_all(node.body.as_bytes())
                    .map_err(|err| ExecError {
                        line: node.line,
                        message: format!("failed to append '{}': {err}", path.display()),
                    })?;
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::FileAppend,
                    detail: format!("appended {}", path.display()),
                });
            }
            Statement::Read(node) => {
                let path = self.resolve_path(&node.text);
                let content = fs::read_to_string(&path).map_err(|err| ExecError {
                    line: node.line,
                    message: format!("failed to read '{}': {err}", path.display()),
                })?;
                self.context
                    .insert(format!("file:{}", node.text), content.clone());
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::FileRead,
                    detail: format!("read {} ({} bytes)", path.display(), content.len()),
                });
            }
            Statement::Exec(node) => {
                let output = run_shell(&node.text).map_err(|message| ExecError {
                    line: node.line,
                    message,
                })?;
                self.context
                    .insert("prev:stdout".to_string(), output.stdout.clone());
                self.context
                    .insert("prev:stderr".to_string(), output.stderr.clone());
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Exec,
                    detail: format!(
                        "status={} stdout={}B stderr={}B",
                        output.status,
                        output.stdout.len(),
                        output.stderr.len()
                    ),
                });
            }
            Statement::Tool(node) => {
                let result = self.invoke_tool(node)?;
                self.context
                    .insert(format!("tool:{}", node.name), result.clone());
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Tool,
                    detail: format!("{} -> {}", node.name, result),
                });
            }
            Statement::Context(node) => {
                let detail = if let Some(value) = self.context.get(&node.text) {
                    format!("{} -> {}", node.text, value)
                } else {
                    format!("{} (unresolved)", node.text)
                };
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Context,
                    detail,
                });
            }
            Statement::Log(node) => {
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Log,
                    detail: node.text.clone(),
                });
            }
            Statement::Error(node) => {
                let message = match &node.code {
                    Some(code) => format!("{code}: {}", node.message),
                    None => node.message.clone(),
                };
                return Err(ExecError {
                    line: node.line,
                    message,
                });
            }
            Statement::Summary(node) => {
                self.events.push(Event {
                    line: node.line,
                    kind: EventKind::Summary,
                    detail: node.text.clone(),
                });
            }
        }
        Ok(())
    }

    fn dialogue_write(&mut self, node: &FileBlock) -> Result<ResponseStatement, ResponseStatement> {
        let path = self.resolve_path(&node.path);
        if let Err(err) = ensure_parent_dir(&path, node.line) {
            return Err(dialogue_error(
                node.line,
                "E_WRITE",
                format!("failed to prepare '{}': {}", path.display(), err.message),
            ));
        }
        if let Err(err) = fs::write(&path, &node.body) {
            return Err(dialogue_error(
                node.line,
                "E_WRITE",
                format!("failed to write '{}': {err}", path.display()),
            ));
        }
        Ok(ResponseStatement::Write(LineText {
            line: node.line,
            text: format!("{} ok", node.path),
        }))
    }

    fn dialogue_append(
        &mut self,
        node: &FileBlock,
    ) -> Result<ResponseStatement, ResponseStatement> {
        let path = self.resolve_path(&node.path);
        if let Err(err) = ensure_parent_dir(&path, node.line) {
            return Err(dialogue_error(
                node.line,
                "E_APPEND",
                format!("failed to prepare '{}': {}", path.display(), err.message),
            ));
        }
        let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => file,
            Err(err) => {
                return Err(dialogue_error(
                    node.line,
                    "E_APPEND",
                    format!("failed to open '{}' for append: {err}", path.display()),
                ));
            }
        };
        if let Err(err) = file.write_all(node.body.as_bytes()) {
            return Err(dialogue_error(
                node.line,
                "E_APPEND",
                format!("failed to append '{}': {err}", path.display()),
            ));
        }
        Ok(ResponseStatement::Append(LineText {
            line: node.line,
            text: format!("{} ok", node.path),
        }))
    }

    fn dialogue_read(&mut self, node: &LineText) -> Result<ResponseStatement, ResponseStatement> {
        let path = self.resolve_path(&node.text);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) => {
                return Err(dialogue_error(
                    node.line,
                    "E_READ",
                    format!("failed to read '{}': {err}", path.display()),
                ));
            }
        };
        self.context
            .insert(format!("file:{}", node.text), content.clone());
        Ok(ResponseStatement::Read(FileBlock {
            line: node.line,
            path: node.text.clone(),
            body: content,
        }))
    }

    fn dialogue_exec(&mut self, node: &LineText) -> (Vec<ResponseStatement>, bool) {
        match run_shell_capture(&node.text) {
            Ok(output) => {
                self.context
                    .insert("prev:stdout".to_string(), output.stdout.clone());
                self.context
                    .insert("prev:stderr".to_string(), output.stderr.clone());
                (
                    vec![
                        ResponseStatement::Exec(MetaBlock {
                            line: node.line,
                            target: node.text.clone(),
                            fields: vec![
                                ("exit".to_string(), output.status.to_string()),
                                ("stdout_ref".to_string(), "prev:stdout".to_string()),
                                ("stderr_ref".to_string(), "prev:stderr".to_string()),
                                ("stdout_bytes".to_string(), output.stdout.len().to_string()),
                                ("stderr_bytes".to_string(), output.stderr.len().to_string()),
                                ("dedupe".to_string(), "miss".to_string()),
                            ],
                        }),
                        ResponseStatement::Context(FileBlock {
                            line: node.line,
                            path: "prev:stdout".to_string(),
                            body: output.stdout,
                        }),
                        ResponseStatement::Context(FileBlock {
                            line: node.line,
                            path: "prev:stderr".to_string(),
                            body: output.stderr,
                        }),
                    ],
                    false,
                )
            }
            Err(message) => (vec![dialogue_error(node.line, "E_EXEC", message)], true),
        }
    }

    fn dialogue_tool(&mut self, node: &ToolCall) -> (Vec<ResponseStatement>, bool) {
        match self.invoke_tool(node) {
            Ok(result) => {
                let result_ref = format!("tool:{}", node.name);
                self.context.insert(result_ref.clone(), result.clone());
                (
                    vec![
                        ResponseStatement::Tool(MetaBlock {
                            line: node.line,
                            target: node.name.clone(),
                            fields: vec![
                                ("status".to_string(), "ok".to_string()),
                                ("result_ref".to_string(), result_ref.clone()),
                                ("dedupe".to_string(), "miss".to_string()),
                            ],
                        }),
                        ResponseStatement::Context(FileBlock {
                            line: node.line,
                            path: result_ref,
                            body: result,
                        }),
                    ],
                    false,
                )
            }
            Err(err) => (vec![dialogue_error(node.line, "E_TOOL", err.message)], true),
        }
    }

    fn dialogue_context(
        &mut self,
        node: &LineText,
    ) -> Result<ResponseStatement, ResponseStatement> {
        let Some(value) = self.context.get(&node.text).cloned() else {
            return Err(dialogue_error(
                node.line,
                "E_CONTEXT",
                format!("unresolved context ref '{}'", node.text),
            ));
        };
        Ok(ResponseStatement::Context(FileBlock {
            line: node.line,
            path: node.text.clone(),
            body: value,
        }))
    }

    fn resolve_path(&self, raw: &str) -> PathBuf {
        let path = Path::new(raw);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    fn invoke_tool(&self, call: &ToolCall) -> Result<String, ExecError> {
        match call.name.as_str() {
            "echo" => Ok(tool_text(call).unwrap_or_default()),
            "upper" => Ok(tool_text(call).unwrap_or_default().to_uppercase()),
            "pwd" => Ok(self.cwd.display().to_string()),
            other => Err(ExecError {
                line: call.line,
                message: format!("unknown tool '{other}'"),
            }),
        }
    }
}

fn is_builtin_tool(name: &str) -> bool {
    matches!(name, "echo" | "upper" | "pwd")
}

fn ensure_parent_dir(path: &Path, line: usize) -> Result<(), ExecError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| ExecError {
            line,
            message: format!("failed to create '{}': {err}", parent.display()),
        })?;
    }
    Ok(())
}

fn tool_text(call: &ToolCall) -> Option<String> {
    match &call.args {
        ToolArgs::None => None,
        ToolArgs::Inline(args) => Some(args.join(" ")),
        ToolArgs::Kv(pairs) => pairs
            .iter()
            .find(|(key, _)| key == "text")
            .map(|(_, value)| value.clone())
            .or_else(|| {
                Some(
                    pairs
                        .iter()
                        .map(|(key, value)| format!("{key}={value}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            }),
    }
}

struct ShellOutput {
    status: i32,
    stdout: String,
    stderr: String,
}

fn run_shell_capture(command: &str) -> Result<ShellOutput, String> {
    #[cfg(target_os = "windows")]
    let output = Command::new("cmd").args(["/C", command]).output();

    #[cfg(not(target_os = "windows"))]
    let output = Command::new("sh").args(["-lc", command]).output();

    let output = output.map_err(|err| format!("failed to start shell: {err}"))?;
    let status = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    Ok(ShellOutput {
        status,
        stdout,
        stderr,
    })
}

fn run_shell(command: &str) -> Result<ShellOutput, String> {
    let output = run_shell_capture(command)?;
    if output.status == 0 {
        Ok(output)
    } else {
        Err(format!(
            "shell exited with status {}; stdout='{}'; stderr='{}'",
            output.status,
            output.stdout.trim_end(),
            output.stderr.trim_end()
        ))
    }
}

fn dialogue_error(line: usize, code: &str, message: String) -> ResponseStatement {
    ResponseStatement::Error(ErrorReport {
        line,
        code: Some(code.to_string()),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_basic_program() {
        let source = "\
!v 1
!h hello
!w src/main.rs:
fn main() {}
!.
!x cargo run
!s done
";

        let program = parse_program(source).expect("program should parse");
        assert_eq!(program.statements.len(), 5);
        assert!(matches!(program.statements[0], Statement::Version(_)));
        assert!(matches!(program.statements[2], Statement::Write(_)));
    }

    #[test]
    fn parses_escaped_terminator_in_block() {
        let source = "\
!w note.txt:
line 1
!..
line 3
!.
";

        let program = parse_program(source).expect("program should parse");
        let Statement::Write(block) = &program.statements[0] else {
            panic!("expected write block");
        };
        assert_eq!(block.body, "line 1\n!.\nline 3");
    }

    #[test]
    fn parses_response_program_basic() {
        let source = "\
@v 1
@r note.txt:
hello
@.
@x cargo test:
exit=0
stdout_ref=prev:stdout
@.
@s done
";

        let program = parse_response_program(source).expect("response program should parse");
        assert_eq!(program.statements.len(), 4);
        assert!(matches!(program.statements[1], ResponseStatement::Read(_)));
        assert!(matches!(program.statements[2], ResponseStatement::Exec(_)));
    }

    #[test]
    fn response_program_round_trips_through_rendering() {
        let program = ResponseProgram {
            statements: vec![
                ResponseStatement::Version(LineText {
                    line: 1,
                    text: "1".to_string(),
                }),
                ResponseStatement::Question(LineText {
                    line: 2,
                    text: "which binary should be edited?\ncli or daemon".to_string(),
                }),
                ResponseStatement::Context(FileBlock {
                    line: 3,
                    path: "mem:goal".to_string(),
                    body: "ship the cli".to_string(),
                }),
                ResponseStatement::Summary(LineText {
                    line: 4,
                    text: "turn complete".to_string(),
                }),
            ],
        };

        let rendered = program.render();
        let reparsed = parse_response_program(&rendered).expect("rendered response should parse");
        assert_eq!(rendered, reparsed.render());
    }

    #[test]
    fn rejects_unterminated_block() {
        let source = "\
!w note.txt:
hello
";

        let err = parse_program(source).expect_err("missing block terminator should fail");
        assert_eq!(err.line, 1);
        assert!(err.message.contains("unterminated block"));
    }

    #[test]
    fn rejects_bad_tool_block() {
        let source = "\
!t echo:
bad
!.
";

        let err = parse_program(source).expect_err("tool block should require key=value");
        assert_eq!(err.line, 1);
        assert!(err.message.contains("key=value"));
    }

    #[test]
    fn rejects_text_command_with_inline_text_and_block() {
        let source = "\
!h hello:
world
!.
";

        let err =
            parse_program(source).expect_err("text commands should not accept inline and block");
        assert_eq!(err.line, 1);
        assert!(err.message.contains("inline text or a block"));
    }

    #[test]
    fn runtime_writes_reads_and_invokes_tool() {
        let temp_root = temp_dir("aix-runtime");
        let source = "\
!w note.txt:
hello
!.
!a note.txt:
 world
!.
!r note.txt
!t upper:
text=hello aix
!.
";

        let program = parse_program(source).expect("program should parse");
        let mut runtime = Runtime::new(&temp_root);
        runtime.run(&program).expect("runtime should succeed");

        let content =
            fs::read_to_string(temp_root.join("note.txt")).expect("note.txt should exist");
        assert_eq!(content, "hello world");
        assert_eq!(
            runtime.context.get("file:note.txt").map(String::as_str),
            Some("hello world")
        );
        assert_eq!(
            runtime.context.get("tool:upper").map(String::as_str),
            Some("HELLO AIX")
        );

        let _ = fs::remove_dir_all(temp_root);
    }

    #[test]
    fn dialogue_turn_dedupes_repeated_read() {
        let temp_root = temp_dir("aix-dialogue-read");
        fs::write(temp_root.join("note.txt"), "hello dialogue").expect("note.txt should exist");
        let source = "\
!v 1
!r note.txt
!r note.txt
!s done
";

        let program = parse_program(source).expect("program should parse");
        let mut runtime = Runtime::new(&temp_root);
        let result = runtime.run_dialogue_turn(&program);

        assert!(result.saw_observation_request);
        assert!(
            result
                .response
                .statements
                .iter()
                .filter(|statement| matches!(statement, ResponseStatement::Read(_)))
                .count()
                == 1
        );
        assert!(result.response.statements.iter().any(|statement| matches!(
            statement,
            ResponseStatement::Log(node) if node.text.contains("dedupe hit r|")
        )));

        let _ = fs::remove_dir_all(temp_root);
    }

    #[test]
    fn dialogue_turn_exposes_exec_output_as_context() {
        let temp_root = temp_dir("aix-dialogue-exec");
        let source = "\
!v 1
!x echo hello
!c prev:stdout
!s inspect output
";

        let program = parse_program(source).expect("program should parse");
        let mut runtime = Runtime::new(&temp_root);
        let result = runtime.run_dialogue_turn(&program);

        assert!(result.saw_observation_request);
        assert!(
            result
                .response
                .statements
                .iter()
                .any(|statement| matches!(statement, ResponseStatement::Exec(_)))
        );
        assert!(result.response.statements.iter().any(|statement| matches!(
            statement,
            ResponseStatement::Context(block)
                if block.path == "prev:stdout" && block.body.contains("hello")
        )));

        let _ = fs::remove_dir_all(temp_root);
    }

    #[test]
    fn conformance_samples_parse() {
        let samples = [
            "samples/conformance_a1_minimal.aix",
            "samples/conformance_a2_escape.aix",
            "samples/conformance_a3_tool_block.aix",
            "samples/conformance_a4_workflow.aix",
            "samples/conformance_a5_error.aix",
            "samples/hello.aix",
            "samples/remote_model_test.aix",
        ];

        for sample in samples {
            let source = load_sample(sample);
            parse_program(&source).unwrap_or_else(|err| {
                panic!("sample '{}' should parse, got: {}", sample, err);
            });
        }
    }

    #[test]
    fn remote_model_sample_executes_successfully() {
        let temp_root = temp_dir("aix-remote-model");
        let source = load_sample("samples/remote_model_test.aix");
        let program = parse_program(&source).expect("sample should parse");
        let mut runtime = Runtime::new(&temp_root);
        let events = runtime.run(&program).expect("sample should execute");

        assert!(
            events
                .iter()
                .any(|event| matches!(event.kind, EventKind::Summary)),
            "execution should emit a summary event"
        );
        assert_eq!(
            fs::read_to_string(temp_root.join("note.txt")).expect("note.txt should exist"),
            "line 1\n!.\nline 3"
        );

        let _ = fs::remove_dir_all(temp_root);
    }

    #[test]
    fn explicit_error_sample_fails_at_runtime() {
        let temp_root = temp_dir("aix-error");
        let source = load_sample("samples/conformance_a5_error.aix");
        let program = parse_program(&source).expect("sample should parse");
        let mut runtime = Runtime::new(&temp_root);
        let err = runtime
            .run(&program)
            .expect_err("explicit error sample should fail");

        assert_eq!(err.line, 3);
        assert!(err.message.contains("E_TOOL"));

        let _ = fs::remove_dir_all(temp_root);
    }

    #[test]
    fn validation_rejects_unknown_tool_by_default() {
        let source = "\
!v 1
!t web.search:
q=rust
!.
";

        let program = parse_program(source).expect("program should parse");
        let err = validate_program(&program, &ValidationOptions::default())
            .expect_err("unknown tool should fail validation");

        assert_eq!(err.line, 2);
        assert!(err.message.contains("unknown tool"));
    }

    #[test]
    fn validation_can_allow_unknown_tools() {
        let source = "\
!v 1
!t web.search:
q=rust
!.
";

        let program = parse_program(source).expect("program should parse");
        let options = ValidationOptions {
            require_version: true,
            allow_unknown_tools: true,
        };

        validate_program(&program, &options).expect("validation should allow unknown tools");
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time should be monotonic")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{stamp}"));
        fs::create_dir_all(&path).expect("temp dir should be created");
        path
    }

    fn load_sample(relative_path: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative_path);
        fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!("failed to load sample '{}': {err}", path.display());
        })
    }
}
