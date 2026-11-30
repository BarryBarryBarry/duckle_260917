# Otter ETL architecture guide

> What Otter ETL is made of, how the parts work together, and above all what the built-in **Agent** can do and where its limits are. The last section lists where credentials live and what is protected, matching Settings → Security & privacy.
>
> This guide ships with the app. A workspace can carry its own version at `guide/architecture.<lang>.md`, which is shown instead.

> **Origin**: Built on the open-source [Duckle](https://github.com/slothflowlabs/duckle) (MIT / Apache-2.0), which is why `duckle-*` modules and the `.duckle/` folder keep its name.

![Otter ETL architecture](./images/architecture.en.svg)

## 1. In one paragraph

Otter ETL is a local-first visual ETL tool. You build pipelines by placing nodes on a canvas, and **DuckDB** (or another engine) executes them. The same workspace folder can be edited and run in the desktop app, or handed to a server (`duckle-runner`) that runs it on a schedule with nobody watching. The desktop app has a built-in **Agent** that, from plain language, looks up components, builds pipelines, validates, test-runs and debugs. It works through the same **MCP tool set** offered to external AI tools, and every step is bound by an allowlist and confirmations.

## 2. Layers

The diagram has five layers, top to bottom:

| Layer | Parts | Notes |
| --- | --- | --- |
| ① Entry points | Desktop, Web, CLI, external MCP clients | Four ways in, one workspace format |
| ② Frontend | React + @xyflow canvas, right tool strip, bottom panel | One codebase for desktop and web |
| ③ Agent / backend | Pi agent, policy, skills, subagents, duckle-mcp; Tauri commands, runner, scheduler, secrets | The Agent is desktop-only |
| ④ Execution | workflow-engine, execution-core, transform / stream-engine, connectors, engines | Turns pipeline JSON into real reads and writes |
| ⑤ Workspace & storage | `pipelines/`, `runs/`, `logs/`, `guide/`, `.duckle/`, ... | An ordinary folder you can put in git |

### 2.1 Entry points

- **Desktop** (`apps/desktop`, Tauri): the full editor. Previews, runs and schedules locally, and hosts the Agent.
- **Web** (`duckle-runner web`): the same editor in a browser, on the server's workspace. Sign-in required; actions are role-checked.
- **Management console** (`duckle-runner serve`): runs, schedules, history, people and audit on the server.
- **CLI** (`duckle-runner`): headless runs, plus `sql`, `backfill`, `baseline`, `contracts`, `build` and more. `build` packs a pipeline into a single self-contained executable.
- **External MCP clients**: Claude Desktop, Claude Code and other MCP tools can connect to `duckle-mcp` directly and use the same tools as the built-in Agent.

### 2.2 Frontend

- `frontend/src/App.tsx` is the shell. The panels live in `frontend/src/workflow-ui/`: the canvas editor (Canvas · Plan · Run · History), the right tool strip (Properties · Agent · Guide) and the bottom panel (Problems · Output).
- **`tauri-bridge.ts` is the only path to the backend.**
- In the web edition, `web-shim` turns those calls into HTTP requests to `/api/cmd/<command>`, answered by `duckle-runner`. That is how one frontend runs on the desktop and in a browser.

### 2.3 Backend services

- **Tauri commands** (`apps/desktop/src/lib.rs`): the desktop backend — runs, files, connections, starting and stopping the Agent.
- **`duckle-runner serve / web`** (`crates/duckle-runner`): sign-in (accounts, tokens, OIDC, API keys), three roles (viewer / operator / admin), audit log, run metrics and scheduling.
- **scheduler** (`crates/scheduler`): cron, interval and event triggers. When several processes share a workspace, a per-pipeline lock under `.duckle/locks/` stops double runs.
- **duckle-secrets** (`crates/duckle-secrets`): encryption of connection credentials, shared by desktop and server.

### 2.4 Execution

| Module | Role |
| --- | --- |
| `workflow-engine` | DAG validation, schema propagation, optimization, topological order |
| `execution-core` | Engine-agnostic logical plan and engine trait |
| `transform-engine` | Arrow-native vectorized filter / project / join / aggregate |
| `stream-engine` | Bounded, backpressure-aware streaming and incremental operators |
| `connectors` | Files, databases, streams and object stores |
| `duckdb-engine` | **Default engine**, driven through the DuckDB CLI rather than linking libduckdb |
| `slothdb-engine` | Optional engine, chosen per pipeline or per run |
| `duckle-gpu` | Optional GPU compute (wgpu: Vulkan / DX12 / Metal) |
| `duckle-lance` | LanceDB reads and writes in a separate process, to keep dependencies apart |
| `metadata`, `plugin-sdk`, `runtime` | Pipeline / schema / lineage types, plugin SDK, app state and log streaming |

## 3. Agent capabilities

### 3.1 What it is

The **Agent** in the right tool strip is driven by an embedded **Pi coding agent** (npm `@earendil-works/pi-coding-agent`):

- The app ships its own Node.js and Pi (`pi-node`, `pi-runtime.tar`, embedded in the desktop binary) and installs them on first use. **You don't need Node installed.**
- One Pi process per workspace, in **RPC mode** (`--mode rpc`), exchanging JSON lines over stdin/stdout, with the workspace as its working directory.
- It runs with `PI_OFFLINE=1` and `PI_TELEMETRY=0`: no update checks and no reporting. Its only network traffic goes to the model endpoint you configure.
- The Agent is **desktop-only**; neither the web edition nor the server runs it.

### 3.2 How one message flows

1. Opening the Agent panel calls `agentStart`. The backend reads the AI settings, writes Pi's configuration (model, MCP server, system prompt, bundled skill, policy extension, subagent definitions) and starts Pi.
2. Sending a message prepends a **context block** (see 3.5). A message starting with `/skill:<name>` has that skill expanded into it first.
3. Pi calls your model, which decides whether to call tools: MCP tools, the read-only `read`, or a subagent.
4. Every tool call passes the policy in `duckle-bridge.ts` (see 3.7) before it runs.
5. Pi's output streams back to the UI as events: text and thinking deltas, tool start / progress / end, subagents, the skill used, confirmation cards, token usage.
6. You answer a confirmation card in the UI, and `agentUiReply` sends your choice back.

### 3.3 The tools: duckle-mcp

`crates/duckle-mcp` is a standard **MCP server** (JSON-RPC 2.0 over stdio) that validates and runs in-process with the DuckDB engine. The built-in Agent and external MCP clients use **the same tools**:

| Group | Tools | What they do |
| --- | --- | --- |
| Catalog | `list_components`, `component_capabilities`, `get_component_schema`, `asset_freshness` | Which nodes exist, their settings and capabilities, how fresh an asset is |
| Authoring | `create_pipeline`, `update_pipeline`, `list_pipelines`, `read_pipeline`, `diff_pipelines` | Create or change pipelines; they appear in the project tree |
| Checking | `validate_pipeline`, `verify_pipeline`, `check_node_sql`, `complete_node_sql`, `suggest_contracts`, `trust_report`, `schema_drift` | Structure checks, SQL checks and completion, contract suggestions, trust report, schema drift |
| Lineage / impact | `pipeline_lineage`, `pipeline_impact`, `workspace_impact` | Column lineage and what a change affects downstream |
| Execution | `run_pipeline`, `run_tests`, `backfill`, `read_run_logs` | Run pipelines or tests, backfill, read run logs |
| Incremental state | `backfill_list`, `backfill_set`, `backfill_clear` | Inspect and adjust watermarks |
| Data baselines | `baseline_list`, `baseline_inspect`, `baseline_accept`, `baseline_clear` | Manage data snapshots used for comparison |
| Packaging | `build_pipeline` | A standalone single-file artifact |
| Connections | `list_connections`, `create_connection` | List or create connections (never returns passwords or other secrets) |

It also serves two resources (`duckle://catalog`, `duckle://pipeline-format`) and a `generate_pipeline` prompt. Tool failures come back as ordinary results (`isError: true`), so the model can read the reason and correct itself.

### 3.4 Skills and subagents

- **Bundled skill `duckle-etl`**: the standard way to build a pipeline — list connections → look up components and their settings → create → validate → run.
- **Workspace skills** live at `<workspace>/.duckle/skills/<name>/SKILL.md` (YAML front matter with `name` and `description`, Markdown steps below). They are re-read on every message and called with `/skill:<name>`; the model can also pick one by its description. Use them for team conventions such as naming rules or a standard migration recipe.
- **Subagents**: the main Agent can hand work to a specialist through the `duckle_subagent` tool. **Subagents have read-only tools only.**
  - `pipeline-checker` looks for problems in a pipeline's structure and settings.
  - `run-debugger` reads run logs to find why a run failed.

### 3.5 The context the Agent gets

Every message carries a context block:

- The workspace path.
- The connections chosen under Data sources, each with its **source / target / both** role. Only id, name, kind, host, port, database and schema — **never passwords or other secrets**.
- Selected assets, such as the failing node and error of a run.
- Attachments, copied to `.duckle/pi-agent/attachments/<conversation>/`. There is a per-file size limit, and **executables, installers, libraries and scripts are always refused**. The folder is kept out of git and deleted with its conversation.

The Agent can also open workspace files with the read-only `read` tool, but not anything under `.duckle/` or `.git/`.

### 3.6 Agent features in the UI

- **Build or change pipelines by chat**: describe what you need; the Agent looks up components, writes the pipeline, validates it and, with your confirmation, test-runs it.
- **Ask Agent**: after a failed run, click it in the bottom Output panel. The failure goes to the Agent as context, and it can send `run-debugger` to read the logs.
- **Conversation history**: each conversation is stored as `<workspace>/.duckle/<store>/conversations/<id>.json`, with titles and pinning, and can be picked up later.
- **Skill menu**: type `/` to pick a workspace skill.

### 3.7 Safety boundaries

Three layers limit what the Agent can do:

1. **Pi is locked down.** Shell, edit, write, grep / find / ls and the other built-ins are disabled; only the read-only `read` remains. `--no-approve` means a workspace's own `.pi` settings, extensions or MCP servers cannot widen this.
2. **Tool allowlist and confirmation** (`duckle-bridge.ts`):
   - Read-only tools (lookups, checks, lineage, logs) run directly.
   - `create_pipeline` / `update_pipeline` run directly, but pipeline ids may not contain path separators.
   - **Anything that writes data, runs or changes state needs your confirmation**: running pipelines or tests, backfills, watermark changes, accepting or clearing baselines, packaging, creating connections, and any tool the allowlist doesn't know yet.
   - Where nobody can confirm (inside a subagent, for instance), those calls are refused.
3. **Path confinement.** Every path argument must resolve inside the workspace and outside `.duckle/` (keys, settings holding the API key) and `.git/`. The checked absolute path replaces the argument, so what runs is what was checked. A custom `duckdb` executable cannot be passed in.

### 3.8 Model configuration

- Under Settings → AI assistant, choose **OpenAI-compatible**, and enter a base URL, a model name and, optionally, an API key. Any OpenAI Chat Completions–compatible service works, including a self-hosted one.
- The settings are stored in the workspace's `.duckle/settings.json`. The API key reaches Pi through the `DUCKLE_AGENT_API_KEY` environment variable and **is not written into Pi's config files**.
- Saving the settings restarts the Agent, so the next message uses them.
- Without an OpenAI-compatible endpoint configured, the Agent asks you to set one up first.

### 3.9 Using it from external AI tools

`duckle-mcp` can also be added to Claude Desktop, Claude Code or other MCP clients, with the same tools as the built-in Agent. Note that external clients **do not go through** the `duckle-bridge.ts` confirmations; whether writes and runs need approval there depends on that client's own settings.

## 4. Deployment

| Form | How to start | For |
| --- | --- | --- |
| Desktop | Install the app | Building and debugging, using the Agent |
| Web editor | `duckle-runner web --workspace <dir> --dist <frontend build>` | Editing a server's workspace in a browser |
| Management console | `duckle-runner serve --workspace <dir>` | Unattended scheduled runs, history, people |
| CLI / CI | `duckle-runner run …`, `build …` | Pipelines in CI, packaged distribution |
| Docker | `Dockerfile.web`, `docker-compose.web.yml` | Containers |

The desktop app can deploy a pipeline to a server (admin role). **A schedule sent with a pipeline always arrives switched off**, and someone with the operator role has to turn it on. So a leaked CI key can put a file on the server, but cannot make it run.

Server roles:

| Action | viewer | operator | admin |
| --- | :---: | :---: | :---: |
| See the overview, runs, logs, catalog | ● | ● | ● |
| Run pipelines, change or enable schedules | | ● | ● |
| Deploy pipelines, manage people and keys, read the audit log | | | ● |

## 5. The workspace folder

```
<workspace>/
├── duckle.json, repository.json   workspace and project tree
├── pipelines/*.json               pipeline definitions (plain text)
├── contexts/*.json                context variables (plain text, even "secret" ones)
├── runs/  logs/  output/          run history, logs, output
├── guide/                         the workspace's own guides (optional)
│   ├── manual.<lang>.md
│   ├── architecture.<lang>.md
│   └── images/
└── .duckle/                       kept out of git automatically
    ├── connections.duckdb         saved connections (secret fields AES-256-GCM)
    ├── keys/secret.key            the key that decrypts them (plain)
    ├── settings.json              AI settings, including the API key (plain)
    ├── skills/                    workspace skills
    ├── locks/                     per-pipeline run locks
    └── …                          conversations, Agent attachments, ...
```

## 6. Credentials and privacy

| What | Where | Form |
| --- | --- | --- |
| Connection secrets | `.duckle/connections.duckdb` | AES-256-GCM, per value |
| Server API keys | `.duckle/deploy-targets.json` | AES-256-GCM |
| Cached Git token | `.duckle/secrets/git.json` | AES-256-GCM |
| The key that decrypts them | `.duckle/keys/secret.key` | **plain**, beside what it protects |
| Context variables, even "secret" ones | `contexts/*.json` | **plain** |
| AI key and proxy URL | `.duckle/settings.json` | **plain** |
| Values typed into a pipeline field | `pipelines/*.json` | **plain**; use `${ENV:NAME}` |

- Encryption here defends a stray file, a backup or a commit. It **does not defend a copied workspace folder**, because the key travels with it.
- The keys, settings and locks under `.duckle/` are excluded from git automatically.
- The connection details the Agent sees carry no secrets, and it cannot read `.duckle/`.
- **No telemetry.** No analytics, usage reporting or crash reporting of any kind. The one automatic outbound call is a version check against a public GitHub URL that sends nothing about you or your work. The Agent only talks to the model endpoint you configured.

## 7. Further reading

The repository's `docs/current/` folder goes deeper: `architecture.md` (engines and execution), `client-server-architecture.md` (studio and server, storage details), `mcp.md` (the MCP tools), `server-deployment.md` (running a server).
