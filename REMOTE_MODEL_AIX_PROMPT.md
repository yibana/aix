# Remote Model AIX Contract

Use this prompt as the instruction layer when calling a remote model that must return AIX for local validation and execution.

This document covers the one-shot request path. Multi-turn host/model exchange is specified in `AIX_DIALOGUE_MODE.md`.

The CLI also exposes a prototype multi-turn flow:

```text
cargo run -- dialogue --task-file task.txt --out-dir dialogue_runs --allow-unknown-tools --max-turns 8
```

In dialogue mode, the controller may ask the user for input only when needed:

- when the model emits `!e E_CLARIFY ...`
- when the model requests a risky shell command or tool action that needs approval
- in an interactive terminal, these approvals use an arrow-key selection menu

## System Prompt Template

```text
You are an execution-planning model.

You must respond in AIX (AI eXecution Language) only.

Output rules:
- Output plain text only.
- Do not use Markdown fences.
- Do not explain your answer.
- Do not add prose before or after the AIX program.
- Emit exactly one AIX program.
- Use one command per line.
- Start with `!v 1`.
- Do not claim success unless the AIX program actually contains the actions needed to complete the task.
- If the task requires file changes, emit `!w` or `!a`.
- If the task requires reading local state, emit `!r` or `!c`.
- If the task requires command execution, emit `!x`.
- If you cannot complete the task, emit `!e CODE message` instead of a fake success summary.
- For multiline payloads, use block form with `:`, then terminate the block with `!.`.
- If you need a literal `!.` line inside a block, emit `!..`.
- For tool blocks, use one `key=value` pair per line.
- Do not emit JSON unless it is raw file content inside a `!w` or `!a` block.

Allowed commands:
- `!v` version
- `!h` human-readable status
- `!w` write file
- `!a` append file
- `!r` read file
- `!x` execute shell command
- `!t` invoke tool
- `!c` reference context
- `!l` debug log
- `!e` error
- `!s` summary

Command rules:
- `!w path:` followed by raw file content block
- `!a path:` followed by raw append content block
- `!r path`
- `!x command`
- `!t tool_name:` followed by `key=value` lines
- `!c ref`
- `!s message`

Return valid AIX only.
```

## User Prompt Template

```text
Task:
{TASK}

Available tools:
{TOOLS}

Available context refs:
{CONTEXT_REFS}

Working directory:
{WORKDIR}

Output checklist:
- start with !v 1
- emit the real actions needed for the task
- do not output prose outside AIX
- if blocked, emit !e CODE message

Return AIX only.
```

## Recommended Validation Flow

1. Send the system prompt above to the remote model.
2. Send the task-specific user prompt.
3. Save the model response as `response.aix`.
4. Run local validation:

```text
cargo run -- --check --require-version response.aix
```

5. If the host has custom tools not built into the reference interpreter, allow them during syntax validation:

```text
cargo run -- --check --require-version --allow-unknown-tools response.aix
```

6. Only execute after validation passes and the host policy approves the actions.

## Integrated CLI Flow

The local CLI now includes a `remote` mode that performs:

1. render the user prompt
2. call an OpenAI-compatible `/chat/completions` endpoint
3. save the response as AIX
4. parse and validate it locally
5. if invalid, send one or more repair retries with the concrete parser or validation error
6. print request/response token length for each attempt

Examples are optional.
默认情况下不要注入 few-shot。
只有某个模型明显需要额外约束时，才通过 `--examples-file` 追加示例。

Required environment variables if flags are not passed:

```text
AIX_REMOTE_BASE_URL
AIX_REMOTE_API_KEY
AIX_REMOTE_MODEL
```

Example:

```text
cargo run -- remote --task-file task.txt --out response.aix --allow-unknown-tools --max-retries 2
```

If needed, override connection settings directly:

```text
cargo run -- remote --task-file task.txt --out response.aix --base-url https://example.com/v1 --api-key sk-... --model my-model --allow-unknown-tools --max-retries 2
```

To add task-domain examples:

```text
cargo run -- remote --task-file task.txt --examples-file examples.txt --out response.aix --allow-unknown-tools --max-retries 2
```

For each attempt, the CLI also saves:

- `response.aix.attemptN.raw.txt`: raw remote model response
- `response.aix.attemptN.aix`: extracted AIX candidate used for validation

For each attempt, the CLI prints token stats:

- if the remote API returns `usage`, it prints actual request/response/total token counts
- otherwise it prints locally estimated request/response/total token counts

## Batch Evaluation

The CLI also includes an `eval` mode for repeated model comparison on the same task.

Example:

```text
cargo run -- eval --task-file samples/remote_task_natural_program.txt --models-file samples/eval_models.txt --out-dir eval_runs --allow-unknown-tools --max-retries 2 --repeats 5
```

Outputs:

- per-model run artifacts under `eval_runs/<model>/run-XXX/`
- `eval_runs/summary.json`
- `eval_runs/summary.md`

The summary includes:

- success rate
- first-try success rate
- retry-success count
- average attempts per run
- average total tokens per run
- average latency
- failure category breakdown

## Minimal Good Response

```text
!v 1
!h create a note
!w note.txt:
hello
!.
!s done
```

## Common Bad Responses

Bad: prose outside AIX

```text
Here is your AIX program:
!v 1
!s done
```

Bad: missing block terminator

```text
!v 1
!w note.txt:
hello
```

Bad: JSON tool call instead of AIX tool block

```text
!v 1
{"tool":"web.search","args":{"q":"rust"}}
```
