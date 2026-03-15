# AIX Dialogue Mode v0.1

## 1. Status

AIX Dialogue Mode is a transport profile layered on top of core AIX v1.

It does not replace the core `!` command language. It defines how:

- a remote model emits one AIX request turn
- a local executor returns structured observations and execution results
- the controller forwards clarification between the executor, the user, and the model

The goal is to support multi-turn agent operation without adding explicit request IDs, nested envelopes, or JSON wrappers.

## 2. Design Constraints

Dialogue Mode keeps the same priorities as core AIX:

- low token cost
- deterministic parsing
- line-oriented structure
- minimal escaping
- no explicit per-command IDs

The protocol treats the request text itself as the identifier source. Paths, context refs, shell commands, and tool calls already carry enough structure to act as stable signatures.

## 3. Roles

- User: provides the original task and any later clarification
- Model: emits request-side AIX using `!`
- Controller: validates model output, mediates user clarification, and transports turns
- Executor: performs approved actions and emits response-side records using `@`

The controller and executor may be implemented by the same process.

## 4. Turn Model

One dialogue cycle has this form:

1. user sends a natural-language task
2. model returns one AIX request program
3. controller validates the request
4. executor performs allowed actions
5. controller returns one response program using `@`
6. if needed, user clarification is inserted as a later `@u` message
7. model emits the next `!` request program

Core rule:

- one parsed AIX program from the model is one request turn
- deduplication scope is limited to that one request turn
- no response correlation ID is added at the protocol level

## 5. Request Side

The request side is unchanged from AIX v1.

The model emits standard AIX using `!` commands such as:

- `!r path`
- `!c ref`
- `!x command`
- `!t tool_name`
- `!w path:`
- `!a path:`

All request-side grammar, escaping, and validation rules are inherited from core AIX.

### 5.1 Clarification Requests From The Model

If the model cannot continue because a user requirement is missing or ambiguous, the recommended form is:

```aix
!v 1
!e E_CLARIFY Which binary should be modified, cli or daemon?
```

The controller should treat this as a clarification request rather than a terminal failure:

1. prompt the user locally with the question
2. collect the answer
3. return the answer to the model as `@u`
4. continue the next request turn

## 6. Response Side

The response side mirrors the request structure but uses `@` as the command prefix.

### 6.1 Response Lexical Rules

- encoding is UTF-8 text
- blank lines are ignored
- every non-empty line must begin with `@`
- block headers end with `:`
- block terminator is `@.`
- literal `@.` inside a block is encoded as `@..`

### 6.2 Response Grammar

```ebnf
response_program   = { blank_line | response_stmt } ;

response_stmt      = response_inline | response_block ;

response_inline    = "@" op [ws arg_text] line_end ;

response_block     = "@" op [ws arg_text] ":" line_end
                     response_body
                     response_end ;

response_body      = { response_line } ;

response_line      = response_escaped_end | raw_line ;

response_escaped_end = "@.." line_end ;
response_end       = "@." [ws] line_end ;
```

The response parser is intentionally isomorphic to the request parser. Only the prefix and block terminator differ.

## 7. Response Command Set

### 7.1 Command Summary

| Command | Purpose | Typical Form |
| --- | --- | --- |
| `@v` | response dialect version | `@v 1` |
| `@h` | host status message | `@h validation passed` |
| `@w` | file write acknowledgement | `@w src/main.rs ok` |
| `@a` | file append acknowledgement | `@a log.txt ok` |
| `@r` | file read result | `@r Cargo.toml:` |
| `@c` | context result | `@c mem:goal:` |
| `@x` | shell execution result header | `@x cargo test:` |
| `@t` | tool execution result header | `@t web.search:` |
| `@l` | host debug/log record | `@l dedupe hit r|Cargo.toml` |
| `@q` | clarification question | `@q Which binary should be edited?` |
| `@u` | user clarification forwarded to model | `@u Edit the cli binary only.` |
| `@e` | execution, validation, or policy error | `@e E_READ missing file Cargo.toml` |
| `@s` | response summary | `@s turn complete` |

### 7.2 Command Semantics

#### `@v`

Declares the response-side dialect version. Recommended as the first line of every response turn.

#### `@h`

Human-readable host status. Suitable for short progress and policy notes.

#### `@w` and `@a`

Acknowledgements for file mutation commands that were accepted and executed.

Recommended inline form:

```text
@w path ok
@a path ok
```

If the operation fails, the executor should emit `@e` instead of a fake acknowledgement.

#### `@r`

Returns file contents for a prior `!r`.

Syntax:

```text
@r path:
<raw file content>
@.
```

The path is the correlation key. No extra ID is required.

#### `@c`

Returns resolved context content for a prior `!c` or for a well-known runtime ref created by execution.

Syntax:

```text
@c ref:
<raw context content>
@.
```

Typical refs include:

- `mem:goal`
- `prev:stdout`
- `prev:stderr`
- `tool:web.search`

#### `@x`

Returns shell execution metadata. The preferred format is a `key=value` block.

Recommended keys:

- `exit`
- `stdout_ref`
- `stderr_ref`
- `stdout_bytes`
- `stderr_bytes`
- `dedupe`

Example:

```text
@x cargo test:
exit=0
stdout_ref=prev:stdout
stderr_ref=prev:stderr
stdout_bytes=1240
stderr_bytes=0
dedupe=miss
@.
```

The executor may also send matching `@c prev:stdout:` and `@c prev:stderr:` blocks in the same response turn.

#### `@t`

Returns tool execution metadata.

Recommended keys:

- `status`
- `result_ref`
- `dedupe`

Example:

```text
@t web.search:
status=ok
result_ref=tool:web.search
dedupe=miss
@.
```

The concrete tool payload may be returned in a matching `@c tool:web.search:` block.

#### `@l`

Low-level executor log or debug message. Optional. Useful during development and evaluation.

#### `@q`

Requests clarification from the user. Emitted by the controller or executor when execution cannot continue safely without more input.

Example:

```text
@q Which binary should be modified, cli or daemon?
```

#### `@u`

Forwards the user's clarification back to the model in the same compact, machine-readable channel.

Example:

```text
@u Modify the cli binary only.
```

#### `@e`

Signals validation failure, execution failure, policy rejection, or unresolved required input.

Example:

```text
@e E_TOOL unknown tool web.search
```

#### `@s`

Summarizes the end state of the response turn.

## 8. Correlation Without Explicit IDs

Dialogue Mode does not define an explicit `id=` field.

Instead, request correlation is derived from the command signature:

- `!r` uses the normalized path
- `!c` uses the context ref
- `!x` uses the shell kind, working directory, and parsed command text
- `!t` uses the tool name and parsed arguments

The executor should echo the same path, ref, command, or tool name in the corresponding `@` response.

This preserves determinism while avoiding extra token overhead.

## 9. Per-Request Signature Deduplication

### 9.1 Scope

Deduplication is limited to one request turn only.

A request turn is exactly one parsed AIX program emitted by the model.

After the executor finishes responding to that request, the deduplication table is discarded.

### 9.2 Replayable Signatures

Each eligible request can be normalized into a signature:

- `!r path` -> `r|<canonical-path>`
- `!c ref` -> `c|<ref>`
- `!x command` -> `x|<shell>|<cwd>|<command-bytes>`
- `!t name ...` -> `t|<name>|<normalized-args>`

The executor may reuse a prior result from the same request turn when the signature matches and the command is classified as replayable.

### 9.3 Default Replayability

- `!r` is replayable by default
- `!c` is replayable by default
- `!w` is not replayable
- `!a` is not replayable
- `!x` is replayable only if host policy marks it read-only
- `!t` is replayable only if host policy marks it pure or read-only

This keeps the protocol safe when shell commands or tools have side effects.

### 9.4 Response Collapsing

For low-token transport, the executor may collapse duplicate replayable requests into one response entry.

If the executor wants explicit observability during testing, it may emit a matching `@l` entry such as:

```text
@l dedupe hit r|Cargo.toml
```

## 10. Ordering Rules

- statements execute in source order
- deduplication must not reorder execution
- a failed required action may terminate the turn with `@e`
- the controller may refuse unsafe actions before execution and return `@e`

## 11. Safety Policy

Dialogue Mode assumes a host-controlled safety policy.

Recommended default behavior:

- execute read-only requests automatically
- pause before risky shell commands
- pause before risky tool calls
- pause before path mutations that escape the workspace
- ask the user for approval or revision
- send the user's decision back to the model as `@u`

Typical local choices are:

- approve and execute
- deny and ask the model to revise
- provide extra constraints and ask the model to revise
- stop the dialogue

## 12. Practical Guidance for `!c`

`!c` is optional in Dialogue Mode.

It becomes useful only when the host exposes stable named refs, for example:

- `mem:*` for durable memory
- `prev:*` for prior command output
- `tool:*` for prior tool results
- `agent:*` for cross-agent artifacts

If no named refs are advertised, the model should prefer `!r`, `!x`, and `!t`.

## 13. Examples

### 12.1 Duplicate File Read in One Request

Request:

```aix
!v 1
!h inspect package metadata
!r Cargo.toml
!r Cargo.toml
!s waiting for observations
```

Response:

```text
@v 1
@r Cargo.toml:
[package]
name = "ai_dsl"
version = "0.1.0"
@.
@l dedupe hit r|Cargo.toml
@s turn complete
```

### 12.2 Read Context Produced by Command Execution

Request:

```aix
!v 1
!x cargo test
!c prev:stdout
!c prev:stderr
!s inspect test output
```

Response:

```text
@v 1
@x cargo test:
exit=0
stdout_ref=prev:stdout
stderr_ref=prev:stderr
stdout_bytes=248
stderr_bytes=0
dedupe=miss
@.
@c prev:stdout:
running 21 tests
test result: ok. 21 passed
@.
@c prev:stderr:

@.
@s turn complete
```

### 12.3 User Clarification Loop

Controller to model:

```text
@v 1
@q Which binary should be modified, cli or daemon?
```

After the user answers, controller to model:

```text
@v 1
@u Modify the cli binary only.
```

The model then emits the next `!` request turn.

## 14. Reference CLI Prototype

The reference implementation now exposes a prototype dialogue loop:

```text
cargo run -- dialogue --task-file task.txt --out-dir dialogue_runs --allow-unknown-tools --max-turns 8
```

Current prototype behavior:

- remote model turns are validated as normal `!` AIX
- host execution responses are rendered as `@` programs and saved per turn
- `!r` and `!c` are deduplicated conservatively within one request turn
- `!x` and `!t` are executed every time in the current prototype
- the controller prompts the user only when clarification or policy approval is actually required
- in an interactive terminal, user choices use an arrow-key menu with Enter to confirm
- in a non-interactive terminal, the controller falls back to typed numeric choices
- if the model emits `!e E_CLARIFY ...`, the controller asks the user and returns the answer as `@u`
- if a risky action is denied, the controller returns `@u` plus `@e E_POLICY ...` and waits for a revised plan
