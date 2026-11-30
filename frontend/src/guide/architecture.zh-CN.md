# Otter ETL 架构指南

> 本文说明 Otter ETL 由哪些部分组成、它们如何协作，并重点介绍内置 **Agent（智能助手）** 的能力与安全边界。最后一节列出凭据保存在哪里、哪些内容受保护，与「设置 → 安全与隐私」中的说明一致。
>
> 本指南随应用打包发布；工作区可以在 `guide/architecture.<语言>.md` 放一份自己的版本，打开时优先显示工作区里的那份。

> **项目来源**：本项目基于开源项目 [Duckle](https://github.com/slothflowlabs/duckle)（MIT / Apache-2.0）二次开发，因此文中的 `duckle-*` 模块名和 `.duckle/` 目录沿用了原名。

![Otter ETL 整体架构](./images/architecture.zh-CN.svg)

## 1. 一句话概览

Otter ETL 是一个本地优先的可视化 ETL 工具：在画布上拖拽节点编排管道（pipeline），由 **DuckDB** 等引擎执行；同一个工作区文件夹既可以在桌面版里编辑、运行，也可以交给服务器（`duckle-runner`）按计划无人值守地运行。桌面版内置一个 **Agent**，能用自然语言帮你查组件、建管道、校验、试运行和排错——它通过与外部 AI 工具相同的 **MCP 工具集** 来操作工作区，每一步都受白名单和确认机制约束。

## 2. 分层结构

架构图从上到下分为五层：

| 层 | 组成 | 说明 |
| --- | --- | --- |
| ① 入口 | 桌面版、Web 版、命令行、外部 MCP 客户端 | 四种使用方式，共享同一种工作区格式 |
| ② 前端 | React + @xyflow 画布、右侧工具栏、底部面板 | 桌面版和 Web 版是同一套前端代码 |
| ③ Agent 能力层 / 后端服务 | Pi agent、安全策略、Skills、子 Agent、duckle-mcp；Tauri 命令、runner 服务、调度、密钥 | Agent 仅在桌面版提供 |
| ④ 执行层 | workflow-engine、execution-core、transform / stream-engine、connectors、各引擎 | 把管道 JSON 变成真正的数据读写 |
| ⑤ 工作区与存储 | `pipelines/`、`runs/`、`logs/`、`guide/`、`.duckle/` 等 | 一个普通文件夹，可以放进 git |

### 2.1 入口

- **桌面版**（`apps/desktop`，Tauri）：完整的编辑器，可本地预览、运行、调度，并内置 Agent。
- **Web 版**（`duckle-runner web`）：在浏览器里使用同一个编辑器，读写服务器上的工作区；需要登录，按角色授权。
- **管理控制台**（`duckle-runner serve`）：服务器端的运行、调度、历史、人员与审计页面。
- **命令行**（`duckle-runner`）：无界面运行管道，另有 `sql`、`backfill`、`baseline`、`contracts`、`build` 等子命令；`build` 可以把管道打包成单文件可执行产物。
- **外部 MCP 客户端**：Claude Desktop、Claude Code 等支持 MCP 的工具可以直接接入 `duckle-mcp`，使用与内置 Agent 相同的工具。

### 2.2 前端

- 入口是 `frontend/src/App.tsx`，主要界面在 `frontend/src/workflow-ui/`：画布编辑器（画布 · 计划 · 运行 · 历史记录）、右侧工具栏（属性 · Agent · 手册）、底部面板（问题 · 输出）。
- **`tauri-bridge.ts` 是唯一的前后端通道**：所有对后端的调用都经过它。
- 在 Web 版里，`web-shim` 把这些调用改写成 HTTP 请求 `/api/cmd/<命令>`，由 `duckle-runner` 处理，所以同一套前端代码可以同时跑在桌面和浏览器里。

### 2.3 后端服务

- **Tauri 命令**（`apps/desktop/src/lib.rs`）：桌面版的后端入口，包括管道运行、文件读写、连接管理、Agent 启停等。
- **`duckle-runner serve / web`**（`crates/duckle-runner`）：服务器端，负责登录（账号 / 令牌 / OIDC / API Key）、三级角色（viewer / operator / admin）、审计日志、运行指标与调度。
- **scheduler**（`crates/scheduler`）：cron、固定间隔、事件触发。同一工作区被多个进程使用时，靠 `.duckle/locks/` 下的管道级锁文件避免重复运行。
- **duckle-secrets**（`crates/duckle-secrets`）：连接凭据的加解密，桌面版与服务器共用。

### 2.4 执行层

| 模块 | 作用 |
| --- | --- |
| `workflow-engine` | DAG 校验、schema 传播、优化、拓扑排序 |
| `execution-core` | 与引擎无关的逻辑计划和引擎接口 |
| `transform-engine` | 基于 Arrow 的向量化过滤 / 投影 / 关联 / 聚合 |
| `stream-engine` | 有界、带背压的流式与增量算子 |
| `connectors` | 文件、数据库、消息流、对象存储等数据源与目标 |
| `duckdb-engine` | **默认引擎**，通过 DuckDB CLI 执行，而不是链接 libduckdb |
| `slothdb-engine` | 可选引擎，可按管道或按次选择 |
| `duckle-gpu` | 可选的 GPU 计算（wgpu：Vulkan / DX12 / Metal） |
| `duckle-lance` | 独立的 LanceDB 读写进程，避免依赖冲突 |
| `metadata`、`plugin-sdk`、`runtime` | 管道 / schema / 血缘的数据结构、插件 SDK、应用状态与日志流 |

## 3. Agent 能力（重点）

### 3.1 它是什么

右侧工具栏的 **Agent** 由内嵌的 **Pi coding agent**（npm 包 `@earendil-works/pi-coding-agent`）驱动：

- 应用自带 Node.js 运行时和 Pi（`pi-node`、`pi-runtime.tar`，打包进桌面版），首次使用时自动解压安装，**不需要用户自己装 Node**。
- 每个工作区启动一个 Pi 进程，以 **RPC 模式**（`--mode rpc`）通过标准输入 / 输出交换 JSON 消息，工作目录就是当前工作区。
- 运行时设置 `PI_OFFLINE=1`、`PI_TELEMETRY=0`：Pi 不联网检查更新，也不上报任何数据；唯一的网络流量是发往你配置的大模型接口。
- Agent **只在桌面版可用**；Web 版和服务器不运行 Agent。

### 3.2 一次对话是怎么流转的

1. 打开 Agent 面板时，前端调用 `agentStart`。后端读取 AI 设置，写好 Pi 的配置（模型、MCP 服务器、系统提示词、内置 skill、安全策略扩展、子 Agent 定义），然后启动 Pi。
2. 发送消息时，后端会在你的文字前面附上一段**上下文**（见 3.5）；如果消息以 `/skill:<名称>` 开头，会先把对应 skill 的内容展开进去。
3. Pi 调用你配置的大模型。模型决定要不要调用工具：MCP 工具、只读的 `read`，或者把任务交给子 Agent。
4. 每次工具调用都要先经过安全策略 `duckle-bridge.ts`（见 3.7），通过后才真正执行。
5. Pi 的输出被转换成流式事件推回界面：正文增量、思考过程、工具开始 / 进度 / 结束、子 Agent、使用了哪个 skill、需要你确认的操作卡片、Token 用量等。
6. 遇到需要确认的操作，界面弹出确认卡片，你的选择通过 `agentUiReply` 回传给 Agent。

### 3.3 Agent 能调用的工具：duckle-mcp

`crates/duckle-mcp` 是一个标准的 **MCP 服务器**（stdio 上的 JSON-RPC 2.0），校验和运行都直接调用 DuckDB 引擎。内置 Agent 和外部 MCP 客户端用的是**同一套工具**：

| 类别 | 工具 | 能做什么 |
| --- | --- | --- |
| 组件目录 | `list_components`、`component_capabilities`、`get_component_schema`、`asset_freshness` | 查有哪些节点、每个节点的参数与能力、数据资产是否新鲜 |
| 编写管道 | `create_pipeline`、`update_pipeline`、`list_pipelines`、`read_pipeline`、`diff_pipelines` | 新建或修改管道，结果直接出现在项目树里 |
| 检查 | `validate_pipeline`、`verify_pipeline`、`check_node_sql`、`complete_node_sql`、`suggest_contracts`、`trust_report`、`schema_drift` | 结构校验、SQL 检查与补全、数据契约建议、可信度报告、schema 漂移检测 |
| 血缘与影响 | `pipeline_lineage`、`pipeline_impact`、`workspace_impact` | 字段级血缘、改动会影响哪些下游 |
| 执行 | `run_pipeline`、`run_tests`、`backfill`、`read_run_logs` | 运行管道或测试、回填、读取运行日志 |
| 增量状态 | `backfill_list`、`backfill_set`、`backfill_clear` | 查看和调整增量水位 |
| 数据基线 | `baseline_list`、`baseline_inspect`、`baseline_accept`、`baseline_clear` | 管理数据快照基线，用于比对 |
| 打包 | `build_pipeline` | 生成可独立运行的单文件产物 |
| 连接 | `list_connections`、`create_connection` | 列出或新建数据库连接（不会返回密码等机密） |

此外它还提供两个资源（`duckle://catalog` 组件目录、`duckle://pipeline-format` 管道格式说明）和一个 `generate_pipeline` 提示模板。工具出错时以普通结果返回（`isError: true`），模型能读到错误原因并自行修正。

### 3.4 Skills 与子 Agent

- **内置 skill `duckle-etl`**：规定了建管道的标准步骤——列出连接 → 查组件和参数 → 创建管道 → 校验 → 运行。
- **工作区 skill**：放在 `<工作区>/.duckle/skills/<名称>/SKILL.md`（YAML 头部写 `name`、`description`，正文是 Markdown 步骤）。每次发消息都会重新读取，在输入框用 `/skill:<名称>` 调用；模型也能根据描述自己挑选。适合沉淀团队自己的规范，比如命名规则、标准的迁移步骤。
- **子 Agent**：主 Agent 可以通过 `duckle_subagent` 工具把任务交给专职子 Agent，**子 Agent 只有只读工具**：
  - `pipeline-checker`：检查管道结构与配置问题；
  - `run-debugger`：读取运行日志，定位失败原因。

### 3.5 Agent 能看到的上下文

每条消息前会附上一段上下文：

- 当前工作区路径；
- 你在「数据源」里选中的连接，以及每个连接作为**源 / 目标 / 两者**的角色。只包含 id、名称、类型、主机、端口、库、schema，**绝不包含密码等机密**；
- 选中的资产，例如运行失败时的出错节点和错误信息；
- 你上传的附件：复制到 `.duckle/pi-agent/attachments/<会话>/`，有单个文件大小上限，并且**一律拒收可执行文件、安装包、动态库和脚本**；这个目录不进 git，删除会话时一起删除。

另外，Agent 可以用只读的 `read` 工具读取工作区里的文件，但不能读 `.duckle/` 和 `.git/`。

### 3.6 界面里的 Agent 功能

- **对话建管道 / 改管道**：描述需求，Agent 会查组件、写管道、校验，必要时试运行（运行前会请你确认）。
- **让 Agent 诊断**：管道运行失败后，在底部「输出」面板点击，失败信息会作为上下文交给 Agent，它可以再派 `run-debugger` 去读日志。
- **会话历史**：每个会话保存为 `<工作区>/.duckle/<store>/conversations/<id>.json`，支持标题与置顶；随时可以接着上次的对话聊。
- **Skill 菜单**：输入 `/` 可以选择工作区 skill。

### 3.7 安全边界

Agent 能做的事受三层约束：

1. **Pi 本身被收紧**：shell、编辑、写文件、grep / find / ls 等内置工具一律禁用，只保留只读的 `read`；`--no-approve` 让工作区里自带的 `.pi` 设置、扩展或 MCP 服务器无法放宽这些限制。
2. **工具白名单与确认**（`duckle-bridge.ts`）：
   - 只读工具（查询、校验、血缘、读日志等）直接执行；
   - `create_pipeline` / `update_pipeline` 可以直接执行，但管道 id 不能含路径分隔符；
   - **会写数据、运行或改变状态的操作必须你点确认**：运行管道 / 测试、回填、修改水位、接受 / 清除基线、打包、新建连接，以及任何白名单里没有的新工具；
   - 没有界面可以确认时（比如子 Agent 里），这些操作一律拒绝。
3. **路径限制**：所有路径参数必须落在工作区内，并且不能指向 `.duckle/`（密钥、含 API Key 的设置）或 `.git/`；校验后的绝对路径会替换原参数，保证「检查的就是执行的」。不允许传入自定义的 `duckdb` 可执行文件。

### 3.8 模型配置

- 在「设置 → AI 助手」里选择 **OpenAI 兼容接口**，填写 Base URL、模型名和（可选的）API Key，Agent 就能使用。任何兼容 OpenAI Chat Completions 的服务都可以，包括自建的推理服务。
- 配置保存在工作区的 `.duckle/settings.json`。API Key 通过环境变量 `DUCKLE_AGENT_API_KEY` 交给 Pi，**不会写进 Pi 的配置文件**。
- 保存设置后 Agent 会自动重启，下一条消息就会使用新配置。
- 未配置 OpenAI 兼容接口时，Agent 会提示需要先配置模型。

### 3.9 通过外部 AI 工具使用

`duckle-mcp` 也可以单独接入 Claude Desktop、Claude Code 等 MCP 客户端，工具与内置 Agent 相同。但注意：外部客户端**不经过** `duckle-bridge.ts` 的确认机制，写入或运行类操作是否需要确认，取决于该客户端自己的设置。

## 4. 部署形态

| 形态 | 启动方式 | 适合 |
| --- | --- | --- |
| 桌面版 | 安装应用 | 个人开发、调试，使用 Agent |
| Web 编辑器 | `duckle-runner web --workspace <目录> --dist <前端产物>` | 在浏览器里编辑服务器上的工作区 |
| 管理控制台 | `duckle-runner serve --workspace <目录>` | 无人值守地按计划运行、查看历史、管理人员 |
| 命令行 / CI | `duckle-runner run …`、`build …` | 流水线集成、打包分发 |
| Docker | `Dockerfile.web`、`docker-compose.web.yml` | 容器化部署 |

桌面版可以把管道「部署」到服务器（需要 admin 角色）。**随管道一起发送的计划总是以关闭状态到达**，必须由有 operator 角色的人手动开启，所以即使 CI 密钥泄露，也只能放文件，不能让它自己跑起来。

服务器角色：

| 操作 | viewer | operator | admin |
| --- | :---: | :---: | :---: |
| 查看概览、运行记录、日志、目录 | ● | ● | ● |
| 运行管道、修改或启用计划 | | ● | ● |
| 部署管道、管理人员和密钥、查看审计日志 | | | ● |

## 5. 工作区目录

```
<工作区>/
├── duckle.json, repository.json   工作区与项目树
├── pipelines/*.json               管道定义（明文）
├── contexts/*.json                上下文变量（明文，即使标记为 secret）
├── runs/  logs/  output/          运行历史、日志、输出
├── guide/                         工作区自己的手册与架构指南（可选）
│   ├── manual.<语言>.md
│   ├── architecture.<语言>.md
│   └── images/
└── .duckle/                       自动排除在 git 之外
    ├── connections.duckdb         已保存的连接（机密字段 AES-256-GCM 加密）
    ├── keys/secret.key            解密用的密钥（明文）
    ├── settings.json              AI 设置（含 API Key，明文）
    ├── skills/                    工作区 skill
    ├── locks/                     管道运行锁
    └── …                          会话记录、Agent 附件等
```

## 6. 凭据与隐私

| 内容 | 存放位置 | 形式 |
| --- | --- | --- |
| 连接密钥 | `.duckle/connections.duckdb` | AES-256-GCM，逐值加密 |
| 服务器 API 密钥 | `.duckle/deploy-targets.json` | AES-256-GCM |
| 缓存的 Git token | `.duckle/secrets/git.json` | AES-256-GCM |
| 用于解密它们的密钥 | `.duckle/keys/secret.key` | **明文**，与被保护的内容放在一起 |
| 上下文变量（即使标记为 secret） | `contexts/*.json` | **明文** |
| AI 密钥和代理地址 | `.duckle/settings.json` | **明文** |
| 直接填写在管道字段中的值 | `pipelines/*.json` | **明文**；请改用 `${ENV:NAME}` |

- 这里的加密可以防范零散文件、备份或提交造成的泄露，但**无法防范整个工作区文件夹被复制**，因为密钥会随文件夹一起被带走。
- `.duckle/` 下的密钥、设置、锁等内容都会自动排除在 git 之外。
- Agent 拿到的连接信息不含机密，也无法读取 `.duckle/`。
- **无遥测**：没有任何形式的分析、使用情况上报或崩溃上报。唯一的自动外发请求是向公开的 GitHub 地址检查新版本，不会发送任何关于你或你工作的信息。Agent 只会访问你自己配置的大模型接口。

## 7. 延伸阅读

仓库 `docs/current/` 下有更详细的英文文档：`architecture.md`（引擎与执行）、`client-server-architecture.md`（桌面版与服务器的协作、存储细节）、`mcp.md`（MCP 工具）、`server-deployment.md`（服务器部署）。
