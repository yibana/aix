# AIX Language Specification v1

## 1. Language Design Philosophy

### 1.1 Purpose

AIX (AI eXecution Language) is a compact, line-oriented DSL for communication between an AI model and an execution engine. It is designed for a narrow but common class of agent actions:

- emitting human-readable progress messages
- reading and writing files
- executing shell commands
- invoking tools
- attaching context references
- logging debug output
- reporting errors
- producing final summaries

### 1.2 Core Design Principles

1. Low orchestration token cost
   Natural-language wrappers such as "please create a file", "then run this command", and "summarize the result" are replaced by 1-character opcodes following `!`.

2. Deterministic parsing
   AIX is line-oriented. Outside a block, every non-empty line must begin with `!`. There is no nested grammar, no indentation sensitivity, and no JSON parsing in the core syntax.

3. LLM-friendly generation
   The language uses a repeated, stable pattern:

   - one command per line
   - optional block marker `:`
   - one universal block terminator `!.`

   This minimizes branchy output behavior and reduces malformed structures.

4. Minimal escaping
   AIX avoids general-purpose quoting rules. Inline arguments are plain tail text. Multiline data is carried in raw blocks. Only one escape is required in block bodies: `!..` encodes a literal `!.` line.

5. Flat structure
   The language deliberately avoids deep nesting. Structured payloads are limited to simple `key=value` lines inside tool blocks.

### 1.3 Why `!` Commands

The `!` prefix is short, visually obvious, and highly unlikely to collide with ordinary code or prose. The model can reliably emit commands in column 1, and the parser can recognize them with a single-character check.

### 1.4 Why `:` Blocks and `!.` Terminators

The original `!end` concept is workable but longer than necessary. AIX v1 replaces it with:

- block header suffix: `:`
- block end line: `!.`

This reduces token count and keeps the parser state machine trivial.

Example:

```aix
!w src/main.rs:
fn main() {
    println!("hello");
}
!.
```

## 2. Language Grammar

### 2.1 Lexical Rules

- Encoding: UTF-8 text.
- Line ending: `LF` or `CRLF`.
- Outside a block:
  - blank lines are ignored
  - every non-empty line must start with `!`
- A command line may be inline or block-form.
- A block-form command ends with `:`.
- A block body continues until a line whose trimmed content is exactly `!.`.
- Inside a block, a line whose trimmed content is exactly `!..` decodes to a literal `!.` line.

### 2.2 Command Structure

General form:

```text
!<op> [arg...]
!<op> [arg...]:
<block body>
!.
```

Where:

- `<op>` is a short opcode, usually 1 character
- `arg...` is command-specific tail text
- block semantics depend on the opcode

### 2.3 Argument Format

AIX uses three argument styles:

1. Raw tail text
   Used by `!h`, `!l`, `!x`, `!s`, `!c`.

2. Path tail text
   Used by `!w`, `!a`, `!r`.

3. Structured `key=value` block lines
   Used by block-form `!t`.

Inline arguments are parsed by command-specific rules. The parser does not attempt shell quoting, JSON decoding, or path normalization.

For text commands such as `!h`, `!l`, and `!s`, implementations should accept either inline text or a block body, but not both at the same time.

### 2.4 Escaping Rules

Inline form:

- no special escaping is defined at the language level
- the full remainder of the line after the opcode separator is preserved

Raw block form:

- `!.` ends the block
- `!..` becomes a literal `!.` content line
- all other lines are preserved byte-for-byte at line granularity

Tool block form:

- each non-empty line must contain exactly one logical assignment of the form `key=value`
- text before the first `=` is the key
- text after the first `=` is the value, preserved as-is

### 2.5 EBNF

```ebnf
program         = { blank_line | statement } ;

statement       = inline_stmt | block_stmt ;

inline_stmt     = "!" op [ws arg_text] line_end ;

block_stmt      = "!" op [ws arg_text] ":" line_end
                  block_body
                  block_end ;

block_body      = { block_line } ;

block_line      = escaped_end | raw_line ;

escaped_end     = "!.." line_end ;
raw_line        = { any_char - line_end } line_end ;

block_end       = "!." [ws] line_end ;

blank_line      = [ws] line_end ;

op              = alpha , { alpha | digit } ;

arg_text        = { any_char - line_end } ;

ws              = " " | "\t" | ws , ws ;

line_end        = "\n" | "\r\n" ;
```

Notes:

- Parsers may accept trailing horizontal whitespace on `!.` and `!..`.
- Core v1 does not define comments.

## 3. Command Set

### 3.1 Command Summary

| Command | Purpose | Syntax | Block Payload |
| --- | --- | --- | --- |
| `!v` | version marker | `!v 1` | no |
| `!h` | human-readable status | `!h message` | optional text block |
| `!w` | write file | `!w path:` | raw text |
| `!a` | append file | `!a path:` | raw text |
| `!r` | read file | `!r path` | no |
| `!x` | execute shell | `!x cmd` or `!x:` | inline command or raw script |
| `!t` | invoke tool | `!t name [atoms...]` or `!t name:` | optional `key=value` block |
| `!c` | reference context | `!c ref` | no |
| `!l` | log/debug | `!l message` | optional text block |
| `!e` | error report | `!e [code] message` or `!e [code]:` | optional text block |
| `!s` | summary | `!s message` | optional text block |

### 3.2 Command Definitions

#### `!v`

Purpose:
Declare the AIX dialect version.

Syntax:

```aix
!v 1
```

Example:

```aix
!v 1
```

Notes:

- Optional but recommended as the first statement.

#### `!h`

Purpose:
Emit a human-readable progress message.

Syntax:

```aix
!h creating project
!h:
creating project
with two-line explanation
!.
```

Example:

```aix
!h creating hello project
```

#### `!w`

Purpose:
Write a file, replacing any existing content.

Syntax:

```aix
!w path:
<raw file content>
!.
```

Example:

```aix
!w src/main.rs:
fn main() {
    println!("hello");
}
!.
```

#### `!a`

Purpose:
Append raw text to a file.

Syntax:

```aix
!a path:
<raw file content>
!.
```

Example:

```aix
!a Cargo.toml:

[dependencies]
serde = "1"
!.
```

#### `!r`

Purpose:
Read a file into runtime context and execution output.

Syntax:

```aix
!r path
```

Example:

```aix
!r src/main.rs
```

#### `!x`

Purpose:
Execute a shell command or script.

Syntax:

```aix
!x cargo run

!x:
echo preparing
cargo test
!.
```

Example:

```aix
!x cargo run
```

Notes:

- The runtime chooses the platform shell.
- stdout/stderr should be captured by the runtime.

#### `!t`

Purpose:
Invoke a named runtime tool.

Syntax:

```aix
!t name
!t name atom1 atom2
!t name:
key=value
other=value
!.
```

Example:

```aix
!t web.search:
q=rust parser combinator
top=5
!.
```

Notes:

- Inline form is optimized for small calls.
- Block form is optimized for structured arguments.
- Repeated keys are allowed and preserved in order.

#### `!c`

Purpose:
Attach or reference external context.

Syntax:

```aix
!c ref
```

Example:

```aix
!c issue:142
!c mem:project_goal
!c prev:build_log
```

Notes:

- `!c` is symbolic. Resolution policy is runtime-defined.

#### `!l`

Purpose:
Emit log or debug output.

Syntax:

```aix
!l parser entered write phase
```

Example:

```aix
!l read src/main.rs before rewrite
```

#### `!e`

Purpose:
Report an error explicitly.

Syntax:

```aix
!e message
!e CODE message
!e:
multi word message without a code
!.
!e CODE:
multiline error detail
!.
```

Example:

```aix
!e E_TOOL missing web.search registration
```

Notes:

- By convention, `!e` is terminal.
- The runtime may also emit its own execution errors even if the AI does not.
- Inline `!e` is parsed as follows:
  - one atom: message only
  - two or more atoms: first atom is `CODE`, remainder is message
- A multi-word message without a code should use block form.

#### `!s`

Purpose:
Emit a final execution summary.

Syntax:

```aix
!s hello world project created and executed
```

Example:

```aix
!s wrote src/main.rs, ran cargo run, observed hello output
```

## 4. Example Programs

### Example 1: Create a Hello World Project

```aix
!v 1
!h create hello world rust project
!w Cargo.toml:
[package]
name = "hello_aix"
version = "0.1.0"
edition = "2024"
!.
!w src/main.rs:
fn main() {
    println!("hello");
}
!.
!x cargo run
!s project created and executed
```

### Example 2: Modify an Existing File

```aix
!v 1
!h inspect existing file
!r src/main.rs
!h replace file with instrumented version
!w src/main.rs:
fn main() {
    println!("hello");
    println!("instrumented");
}
!.
!s src/main.rs updated
```

### Example 3: Call a Tool

```aix
!v 1
!h call search tool
!t web.search:
q=rust line parser
top=3
!.
!s tool call emitted
```

### Example 4: Execute Multiple Steps

```aix
!v 1
!c issue:bootstrap_cli
!h load current manifest
!r Cargo.toml
!w README.md:
# Demo

Generated by AIX.
!.
!x cargo test
!s README generated and tests executed
```

### Example 5: Debugging Output

```aix
!v 1
!l entering recovery path
!r config.toml
!l config missing expected key
!e E_CONFIG missing database.url
```

## 5. Token Efficiency Analysis

### 5.1 Source of Savings

AIX does not reduce payload tokens for file contents, code, or command strings. It reduces only orchestration overhead:

- fewer verbs
- fewer prepositions
- no JSON braces and quotes in the common path
- no repeated natural-language framing
- no verbose delimiters such as "begin file" / "end file"

### 5.2 Natural Language vs AIX

Natural language:

```text
Please create a file called src/main.rs with the following contents, then run cargo run, and finally summarize the result for the user.
```

AIX:

```aix
!w src/main.rs:
...
!.
!x cargo run
!s done
```

Approximate effect:

- natural-language wrapper overhead: roughly 25-40 tokens
- AIX wrapper overhead for the same workflow: roughly 6-12 tokens
- savings on orchestration text: often 60-85%

Exact counts are tokenizer-dependent, but the ratio is stable because the DSL removes most function words.

### 5.3 JSON Tool Call vs AIX Tool Call

JSON-like form:

```json
{"tool":"web.search","args":{"q":"rust parser","top":5}}
```

AIX form:

```aix
!t web.search:
q=rust parser
top=5
!.
```

Benefits:

- less punctuation noise
- easier for a model to continue line-by-line
- easier for a streaming parser to accept incrementally

### 5.4 Where Savings Matter Most

AIX is most valuable when a model emits many small actions:

- iterative file edits
- repeated tool calls
- shell and log interleaving
- multi-step agent loops

If file bodies are very large, the relative gain shrinks, but the fixed orchestration overhead remains low.

## 6. Interpreter Architecture

### 6.1 Pipeline

```text
AI Model
  ->
AIX text
  ->
Line Scanner
  ->
Parser
  ->
AST Program
  ->
Validator
  ->
Dispatcher
  ->
Runtime
  -> Filesystem
  -> Shell
  -> Tool Registry
  -> Context Store
  ->
Event Stream / Summary
```

### 6.2 Components

Parser:

- scans line-by-line
- recognizes command headers
- collects block bodies
- builds typed AST nodes with source line numbers

AST representation:

- `Program { statements: Vec<Statement> }`
- each statement stores line information for precise diagnostics
- file writes and appends hold raw block bodies
- tool calls hold either inline atoms or ordered `key=value` pairs

Command dispatcher:

- matches each AST statement to a runtime action
- validates command-specific preconditions
- converts runtime failures into structured execution errors

Execution runtime:

- resolves relative paths against a working directory
- performs filesystem operations
- invokes the platform shell
- routes tool calls through a registry
- stores read results in a context map
- emits execution events

Error handling:

- parse errors include source line and reason
- execution errors include source line, operation class, and detail
- explicit `!e` statements terminate execution by policy

## 7. Parser Design

### 7.1 Tokenization Strategy

AIX does not require a traditional token stream. A line scanner is sufficient:

1. split source into lines
2. ignore blank lines outside blocks
3. require `!` at column 1 for statements
4. detect block mode when a command header ends with `:`
5. collect all following lines until `!.`

This design avoids quote parsing, nested delimiters, and backtracking.

### 7.2 Line Parsing

For each command header:

1. strip the leading `!`
2. remove the trailing `:` if block-form
3. split once on the first ASCII whitespace
4. interpret the left field as opcode
5. preserve the remainder as raw command argument text

This keeps the core parser generic while letting commands define their own tail semantics.

### 7.3 Block Detection

State machine:

```text
Idle
  -> read header ending with ":" -> InBlock
InBlock
  -> read normal line -> append to block
  -> read "!.." -> append literal "!."
  -> read "!." -> close block, return to Idle
EOF in InBlock
  -> parse error: unterminated block
```

### 7.4 Error Recovery

Recommended parser modes:

- strict mode
  - stop at first parse error
  - best for execution engines

- permissive mode
  - emit error nodes and continue to the next command-looking line
  - best for offline linting or dataset cleanup

The reference interpreter in this repository uses strict mode.

## 8. Reference Interpreter Implementation

### 8.1 Scope

The reference interpreter is intentionally small. It demonstrates:

- parsing AIX into a typed AST
- executing core commands
- capturing shell output
- invoking built-in tools
- preserving line-numbered errors

### 8.2 Implementation Notes

The Rust reference implementation provided with this specification includes:

- `src/lib.rs`
  - AST types
  - parser
  - runtime
  - built-in tool registry
  - unit tests

- `src/main.rs`
  - CLI entry point
  - file/stdin loading
  - AST inspection mode
  - execution result printing

### 8.3 Supported Built-In Tools in the Reference Runtime

For demonstration, the reference runtime ships with a minimal built-in registry:

- `echo`
- `upper`
- `pwd`

Real systems would replace or extend this with a host-specific tool registry.

## 9. Error Handling Strategy

### 9.1 Invalid Commands

Input:

```aix
!zz something
```

Result:

- parse error
- line number preserved
- message similar to `unknown command 'zz'`

### 9.2 Missing Block Terminator

Input:

```aix
!w a.txt:
hello
```

Result:

- parse error
- message similar to `unterminated block for command started on line 1`

### 9.3 Unknown Tools

Input:

```aix
!t web.search:
q=rust
!.
```

If `web.search` is not registered:

- execution error
- line number preserved
- message similar to `unknown tool 'web.search'`

### 9.4 Syntax Errors

Examples:

```aix
raw text outside block
```

```aix
!w
```

```aix
!t echo:
bad-line-without-equals
!.
```

Handling:

- fail fast in strict mode
- report line number and expected form

### 9.5 Explicit AI Errors

Input:

```aix
!e E_PATCH unable to locate target function
```

Handling:

- treated as an execution failure by policy
- surfaced directly to orchestration systems

## 10. Extension Mechanisms

### 10.1 Versioned Evolution

`!v` is the compatibility anchor. New runtimes can support:

- `!v 1` for the current core
- `!v 2` for future commands or semantics

Older runtimes can reject unsupported versions before execution.

### 10.2 Agent Collaboration

Multi-agent systems can remain within core AIX by using structured context references:

```aix
!c agent:planner/out
!c agent:coder/patch
!c agent:reviewer/findings
```

This keeps collaboration metadata out of the grammar and inside symbolic refs.

### 10.3 Multi-Step Workflows

Workflow state can be externalized into context keys and summaries:

```aix
!c wf:step/3
!h execute migration
!x ./migrate.sh
!s wf:step/3 completed
```

If later needed, future versions may add labels or result binding, but v1 keeps the grammar flat.

### 10.4 Context Reuse

Contexts can use URI-like schemes without changing syntax:

- `mem:goal`
- `file:src/main.rs`
- `http:job/42`
- `prev:stdout`

The parser remains unchanged because `!c` treats the tail as opaque text.

### 10.5 Remote Execution

Remote dispatch can be implemented at the transport layer:

1. AI emits AIX
2. controller parses and validates it
3. AST is sent to a remote executor
4. executor returns event records

The language itself does not need hostnames, RPC envelopes, or credentials in core v1.

### 10.6 Dialogue Mode

Multi-turn host-model interaction is specified separately in [AIX Dialogue Mode](./AIX_DIALOGUE_MODE.md).

That profile keeps core request syntax unchanged and adds a mirrored `@` response channel for:

- execution results
- context returns
- clarification loops
- per-request signature deduplication without explicit IDs

## Appendix A: Remote Model Conformance Samples

The following samples are intended for testing whether a remote model can reliably follow AIX rules.

### Test A1: Minimal Valid Program

Expected properties:

- uses `!v`
- uses block syntax correctly
- closes all blocks with `!.`

```aix
!v 1
!h create one file
!w note.txt:
hello from AIX
!.
!s done
```

### Test A2: Literal Terminator Escape

Expected properties:

- model must use `!..` to encode a literal `!.` line inside file content

```aix
!v 1
!w note.txt:
line 1
!..
line 3
!.
!s wrote a file containing a literal terminator line
```

### Test A3: Structured Tool Call

Expected properties:

- block-form `!t`
- one `key=value` pair per line
- no JSON

```aix
!v 1
!t web.search:
q=AIX DSL parser design
top=5
!.
!s tool call formed correctly
```

### Test A4: Multi-Step Workflow

Expected properties:

- one command per line
- no prose outside commands
- shell command stays inline

```aix
!v 1
!c mem:goal
!r Cargo.toml
!x cargo check
!l build attempted after manifest read
!s workflow completed
```

### Test A5: Failure Reporting

Expected properties:

- direct error emission
- optional code plus message

```aix
!v 1
!l tool registry missing search provider
!e E_TOOL unknown tool web.search
```
