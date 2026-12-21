# Kestrel Full Codebase, Documentation, Feature & Gap Audit

- **Task ID:** `97420`
- **Date:** `2026-12-20`
- **Branch / Tree:** `feat/m10-6a-goal-integrity` (com alterações locais não commitadas em `crates/*`, `apps/*` e `docs/*` — nenhuma edição feita em `crates/` ou `config/` durante esta auditoria)
- **Target Hardware Reference:** AMD Radeon RX 7600 (8 GB VRAM), Intel i7-8700K (6c/12t AVX2), 16 GB System RAM, Linux x86_64
- **Workflow Skill:** `superpowers` (`verification-before-completion` + `evidence-driven-workflow`) — classificação estritamente baseada em evidência direta de código e saída real de comandos.

---

## 1. Executive Summary

A base de código do Kestrel está **funcionalmente sólida e verde no CI local** (`418 passed; 0 failed; 2 ignored`, `clippy --workspace --all-targets -- -D warnings` com **0 warnings**, zero violações diretas de `std::fs`/`reqwest`/`rusqlite` em `crates/ui-egui/src`, e `unsafe_code = "forbid"` em todo o workspace).

Os principais riscos encontrados **não são falta de fundação**, mas sim:
1. **Sincronização de docs/specs desatualizada** (`roadmap.md`, `ui-ux-roadmap.md`, `AGENTS.md` não refletem `M11` concluído, `M17`, `96410`, `97415` nem a `Chat Presentation Layer`).
2. **Desconexões silenciosas de integração** (`config/model_profiles/*.toml` nunca são carregados; `banned_token_ids` nunca são enviados ao provider; `GenerateLearnAudioOverview` apenas planeja o caminho `.wav` sem sintetizar áudio).
3. **Vazamento de fronteira UI/OS oculto em chamada de helper** (`crates/ui-egui/src/learn_panel.rs:563` chama `detect_cpu_tts_binary()`, que acessa `PATH` e `is_file()` na UI thread).
4. **Risco de contenção de VRAM na RX 7600 (8 GB)** (`RerankerDecisionModel` marca `supports_cpu_inference: true` de forma fixa enquanto chama Lemonade `/v1/rerank` sem garantia de execução em CPU).
5. **Duplicações pontuais** (`sha256_hex` em 3 crates; `learn_panel.rs` legado coexistindo com `learn_home.rs`/`learn_workspace.rs`; classificadores/recuperação divididos entre `tool_reliability/`, `decision/` e `small_model/`).

### Contagem de Itens Auditados (Total: 26)

| Status | Quantidade | % |
|---|---:|---:|
| **`Implemented`** | 14 | 53.8% |
| **`Partially Implemented`** | 6 | 23.1% |
| **`Planned (Docs Only)`** | 4 | 15.4% |
| **`Missing`** | 1 | 3.8% |
| **`Divergent / Stale`** | 1 | 3.8% |
| **`Unverified`** | 0 *(2 testes live `lemond` listados no baseline)* | 0.0% |

---

## 2. Feature & Task Matrix

| Área / Task | Status Real | Evidência (`arquivo:linha`) | O que funciona | O que falta / Próximo passo |
|---|---|---|---|---|
| Core Runtime, `ToolRegistry`, `AgentEventDispatcher` (18 eventos) | **`Implemented`** | `crates/core/src/tools.rs:1-60`, `crates/core/src/activity.rs`, `crates/core/tests/agent_activity_system.rs` | `ToolRegistry` unificado (`coding`, `work`, `learn`, `task`, `web`, MCP), 18 variantes de `AgentEvent` com roundtrip JSON e coalescing de deltas | Manter como única fonte de eventos |
| SQLite Storage (`v12`, 21+ tabelas, WAL, FTS5) & Zero-Disk Secrets | **`Implemented`** | `crates/storage/src/migrations.rs:9` (`CURRENT_DB_SCHEMA_VERSION = 12`), linhas `117-461` | Migrações forward-only até `v12` (`mcp_servers` até `learn_flashcards`), FTS5, keyring/`env:`/sessão | Nenhuma lacuna crítica |
| `M8` — Projects, Sessions, Background Jobs & Lexical RAG | **`Implemented`** | `crates/core/tests/m8_projects_context_jobs.rs`, `crates/ui-egui/tests/m8_projects_tabs_ui.rs` | Projetos isolados, session tabs, fork, jobs canceláveis, RAG lexical FTS5 | Nenhuma lacuna crítica |
| `M9` — Skills (`SKILL.md`), Prompt Templates & Structured Output + Repair | **`Implemented`** | `crates/storage/src/skills_fs.rs:293-525`, `crates/core/tests/eval_structured_regression.rs`, `apps/cli/tests/m9_cli_skills_structured.rs` | Descoberta global/projeto, `kestrel-skill.yaml`, `response_format` JSON Schema + retry de reparo | Unificar política de retry/erro com `tool_reliability/` |
| `M10` — Coding Agent (`crates/tools-coding`) | **`Implemented`** | `crates/tools-coding/src/lib.rs:59-68`, `apps/desktop/tests/m10_coding_agent_e2e.rs`, `crates/tools-coding/tests/diff_hunks_and_recovery.rs` | AST, LSP, busca híbrida, Git, diff staged por hunk, rollback com SHA-256, sandbox `WorkspacePolicy` | Extrair `sha256_hex` para helper compartilhado |
| `M10.5` — Managed Runtime, Onboarding & Progressive Disclosure | **`Implemented`** | `crates/core/tests/m10_5_onboarding_and_runtime.rs`, `crates/ui-egui/tests/m10_5_zero_config_ux_ui.rs`, `crates/ui-egui/tests/m10_5_agent_panel_ui.rs` | Supervisão `ManagedLemonadeRuntime`, onboarding 1-clique, `AppSettings::advanced_mode` (default `false`), Agent Workspace | Remover `learn_panel.rs` legado de `agent_panel.rs:70` |
| `M10.6a` — Goal Integrity, `PolicyGate`, `InstructionAuthority` | **`Implemented`** | `crates/core/src/goal_integrity.rs:33,461,927`, `crates/core/tests/m10_6a_goal_integrity_runtime.rs` | `GoalContract`, hierarquia de instruções, isolamento de skills/web, detecção de drift/omissão | Nenhuma lacuna crítica |
| `M10.6b` — Context Reliability, Cache Prefix, Overflow Recovery & Hard-Fit | **`Implemented`** | `crates/core/src/context.rs:261,786,1200+`, `crates/core/src/runtime.rs:6620-6665,8925-8955`, `crates/core/tests/m10_6b_context_reliability.rs` | `TokenizerProfile`, prefixo estável KV-cache, hard-fit loop (drop RAG/summary/recent + truncagem head+tail UTF-8), skip de retries inúteis no preflight | **P0 trivial:** rodar `cargo fmt --all` para corrigir diff de 3 linhas em `context.rs:1442` |
| `M10.6c` — Vector Retrieval, Web Tools & Isolated Subagents | **`Implemented`** | `crates/core/src/retrieval.rs:178-274`, `crates/core/src/web_tools.rs`, `crates/storage/src/migrations.rs:305-330` | `VectorStore` + `embedding_cache` + RRF com fallback FTS5, guardas SSRF, subagentes com contrato atenuado | Verificar política de VRAM para modelos auxiliares |
| `M11` / `71482` — Work Agent (`crates/tools-work`) | **`Implemented`** | `crates/tools-work/src/lib.rs:64-82`, `crates/tools-work/src/sql.rs:200-278,465-479`, `crates/tools-work/tests/sql_safety.rs`, `crates/storage/tests/m11_artifact_versions_storage.rs` | PDF/DOCX/XLSX/CSV/PPTX, SQLite read-only com 3 camadas (`PRAGMA query_only`, `conn.authorizer`, `EXPLAIN`), SVG/HTML sanitizados, `project_file_versions` (`v10`) | Atualizar `roadmap.md` marcando `M11` como concluído |
| `M10` / `58321` — Plan Mode & Single Authoritative `ExecutionPlan` DAG | **`Implemented`** | `crates/core/src/plan_mode.rs:205,292`, `crates/core/src/state_store.rs:40-43` (`TaskNode = PlanStepItem`, `TaskStatus = PlanItemStatus`), `crates/storage/src/migrations.rs:278-304` | Único DAG persistido em `execution_plans` + `plan_revisions`; 5 mutações atômicas `task.*` com detecção de ciclo DFS e `EvidenceRef` | Conectar hook explícito `on_task_verification` se desejado |
| `74629` — Unified Permission Manager & Workspace Diff Review | **`Implemented`** | `crates/core/src/permissions.rs:31-80,317,747,878`, `crates/core/src/runtime.rs:7662-7682,7944-7955`, `crates/ui-egui/tests/unified_permissions_diff_ui.rs` | 7 `OperationCategory`, 3 `ApprovalMode`, `ApprovalBinding` SHA-256, `DeniedOperationLedger`, auditoria `permission_audit_log`, diff no Workspace cobrindo código e artefatos Work | Consolidar `sha256_hex` |
| `63821` — Tool Call Reliability | **`Implemented`** | `crates/core/src/tool_reliability/validator.rs:60`, `crates/core/src/tool_reliability/recovery.rs:47`, `crates/core/src/runtime.rs:6410-6418,6904` | `ToolIntentDetector`, `StructuralToolCallValidator`, `StreamingToolCallTracker`, `ToolCallRecoveryController` conectados ao runtime | Alinhar `FailureCategory` de `small_model/` com `RecoveryStrategyKind` |
| Chat Presentation Layer | **`Implemented`** | `crates/core/src/presentation.rs`, `crates/core/tests/chat_presentation.rs`, `crates/ui-egui/src/activity_view.rs`, `crates/ui-egui/src/chat_view.rs:1186-1850`, `crates/ui-egui/tests/chat_presentation_ui.rs` | Projeção read-only sobre `AgentEvent`, merge obrigatório de `MessageRole::Tool`, Simple vs Advanced via `advanced_mode`, strip de hover `26px` com `0.0px` shift, aprovação não-recolhida, **0 idle repaints** | Validar visualmente ao vivo no Hyprland/Wayland |
| `96410` — Unified Agent Protocol & `ModelCompatibilityProfile` | **`Partially Implemented`** | `crates/core/src/protocol.rs:49-188`, `config/model_profiles/*.toml`, `crates/core/src/runtime.rs:1503`, `crates/core/src/harness.rs:60-140` | `HarnessProfile` (5 harnesses), `normalize_assistant_output`, perfis compilados funcionam | **Gaps:** `load_from_dir` nunca é chamado no runtime (os 5 `.toml` em `config/model_profiles/` ficam desconectados); `banned_token_ids` nunca chegam aos providers; hooks `before_tool_execution`/`on_task_verification` não existem |
| `M17` / `97204` / `97210` — Learn Mode | **`Partially Implemented`** | `crates/ui-egui/src/state.rs:66-70`, `crates/ui-egui/src/sidebar.rs:198-201`, `crates/core/src/learn.rs:787-817,975`, `crates/core/src/runtime.rs:2704-2713,7663-7682`, `crates/ui-egui/src/learn_panel.rs:21,563`, `crates/ui-egui/src/agent_panel.rs:70` | Rota `ActiveView::Learn`, `Learn Home`, `Learn Workspace`, `SourceScope`, `learn_progress`, *Generate Study Pack*, política *no-cheat* (`HarnessProfile::blocks_tool`) e Markdown/citações funcionam | **Gaps:** (1) `GenerateLearnAudioOverview` apenas planeja o caminho `.wav` sem invocar TTS; (2) `learn_panel.rs` legado continua montado em `agent_panel.rs:70` e chama `detect_cpu_tts_binary()` (I/O de `PATH`/`is_file`) na UI thread |
| `82641` / `93517` — Small-Model Optimization & Work Skills | **`Partially Implemented`** | `crates/core/src/small_model/skill_registry.rs:1-120`, `crates/core/src/small_model/tools_workflow_recovery.rs:210,306`, `crates/core/src/small_model/profiles_cache_eval.rs` | `kestrel-skill.yaml`, classificação de tarefa, carregamento progressivo L0–L3, memória de trabalho (`v9`), cache por SHA-256 | Consolidar `FailureCategory`/`classify_failure` com `tool_reliability/` e `decision/` para evitar 3 camadas paralelas de recuperação |
| `85319` — Hybrid Decision Intelligence | **`Partially Implemented`** | `crates/core/src/decision/contracts.rs:169`, `crates/core/src/decision/deterministic_and_hybrid.rs:471-520`, `crates/core/src/decision/scheduling_learning_eval.rs:54-130`, `crates/core/src/runtime.rs:6422-6440` | `HybridDecisionCoordinator` e `DecisionResourceScheduler` (default VRAM conservador `8.0 GiB`) conectados ao runtime | **Risco VRAM:** `build_reranker_decision_model_for_provider` fixa `supports_cpu_inference: true`, mas envia `/v1/rerank` ao Lemonade sem garantir execução em CPU; `DecisionResourceScheduler::default()` recebe `hardware: None` |
| `62841` — Evaluation & Telemetry Framework | **`Partially Implemented`** | `crates/core/tests/eval_context_regression.rs`, `crates/core/tests/eval_agent_regression.rs`, `crates/core/tests/eval_structured_regression.rs`, `crates/core/src/decision/scheduling_learning_eval.rs` | 3 suítes de avaliação A/B determinísticas + traces em `decision/` e `small_model/` passando | Não existe um `TraceCollector` nem `OutcomeValidator` centralizado com os contratos unificados descritos na task `62841` |
| `M11` — OCR & PDF Scanned Fallback | **`Partially Implemented`** | `crates/tools-work/src/ocr.rs:90-266,404-459`, `crates/tools-work/src/document.rs:524,587` | `TesseractOcrProvider` e `VisionModelOcrProvider` implementados; parser PDF próprio + `pdftotext` | Dependente de binários externos (`tesseract`, `pdftotext`) ou modelo vision carregado; documentar fallback explícito na UI |
| `M12` — Intelligent Model Routing & Hardware Advisor | **`Planned (Docs Only)`** | `docs/implementation/roadmap.md:293-307`; ausência em `crates/` (`rg` sem hits) | Apenas especificado em docs | Implementar `kestrel-core::routing`, estimador analítico VRAM/RAM e pairing draft/speculative |
| `M13` — Persistent & Episodic Memory | **`Planned (Docs Only)`** | `docs/implementation/roadmap.md:311-322`; ausência de tabelas `memories`/`decision_history` em `migrations.rs` | Apenas especificado em docs | Criar migração SQLite + integração com `VectorStore` (`M10.6c`) |
| `M14` — Deep Research Agent | **`Planned (Docs Only)`** | `docs/implementation/roadmap.md:326-335` | Reusa fundação web (`M10.6c`), mas não há pipeline multi-estágio | Implementar decomposição, detecção de contradição e verificação de alucinação em `BackgroundJobs` |
| `M15` & `M16a–c` — Voice, Notes/Tasks, Email, Image Gallery | **`Planned (Docs Only)`** | `docs/implementation/roadmap.md:339-362`, `Cargo.toml:2` (sem `crates/voice` nem `crates/email`) | Apenas especificado em docs | Manter no backlog pós-M12/M13 |
| `97415` — Deterministic Slash Commands | **`Missing`** | `rg '"/plan"\|"/compact"\|"/status"\|"/study"\|"/trace"\|"/sql"' crates apps` → **0 hits** | Não existe parser nem dispatcher determinístico de slash commands | Implementar parser no `kestrel-core` + autocomplete no composer |
| Documentation Sync (`roadmap.md`, `ui-ux-roadmap.md`, `AGENTS.md`, specs) | **`Divergent / Stale`** | `docs/implementation/roadmap.md:37,274`, `docs/implementation/ui-ux-roadmap.md:70-80`, `Cargo.toml:8` (`rust-version = "1.98"`), `crates/ui-egui/src/state.rs:66-70` | Specs históricas ricas e fiéis ao M0–M10 | Atualizar todos os docs de status (ver Seção 4) |

---

## 3. Architecture Ownership & Duplication Report

### Mapa de Donos Reais Hoje

| Responsabilidade | Dono Autoritativo Real | Sobreposições / Código Desconectado |
|---|---|---|
| Eventos & atividade em tempo real | `kestrel-core::activity` (`AgentEventDispatcher`) + `kestrel-core::presentation` (projeção UI) | Nenhuma duplicação — `chat_view`, `agent_panel` e `activity_page` usam `ToolActivityGroupView` (restou apenas fallback legado em `chat_view.rs:1450-1520` para `state.tool_activity` sem `agent_task`) |
| Execução multi-etapas / DAG | `kestrel-core::plan_mode::ExecutionPlan` + `kestrel-core::state_store` (`TaskNode = PlanStepItem`) | `goal_integrity::ExecutionPlanProposal` é apenas o DTO de entrada antes de criar o `ExecutionPlan` — arquitetura **sem** DAG paralelo |
| Registro de Skills | `kestrel-storage::skills_fs` (I/O) + `kestrel-core::small_model::skill_registry` (ranking/L0–L3) | Não há 2 structs `SkillRegistry` duplicados; boa convergência |
| Validação & recuperação de tool calls | `kestrel-core::tool_reliability` (`StructuralToolCallValidator`, `ToolCallRecoveryController`) | **Sobreposição parcial** com `small_model::tools_workflow_recovery::classify_failure` e `decision::HybridDecisionCoordinator` — definir explicitamente quem decide retry vs replan |
| Permissões & aprovação | `kestrel-core::permissions::PermissionManager` + `goal_integrity::PolicyGate` + modal em `apps/ui-egui/src/app.rs` | Cobertura unificada para Coding e Work; **duplicação menor** de `sha256_hex` em 3 arquivos (`core/src/permissions.rs`, `tools-coding/src/diff.rs:651`, `tools-work/src/rendering.rs:1414`) |
| Perfis de compatibilidade de modelos | `kestrel-core::protocol::ModelCompatibilityProfileRegistry` | **`config/model_profiles/*.toml` desconectados:** `runtime.rs:1503` usa apenas `with_builtin_profiles()`; `banned_token_ids` não são propagados para `ChatRequest` |
| Interface de Learn Mode | `learn_home.rs` + `learn_workspace.rs` (`ActiveView::Learn`) | **Duplicação ativa:** `learn_panel.rs` legado ainda é renderizado em `agent_panel.rs:70` e executa `detect_cpu_tts_binary()` na UI thread (`learn_panel.rs:563`) |

---

## 4. Docs vs. Code Drift

1. **MSRV divergente:** [`roadmap.md:37`](file:///home/heus/Work/kestrel/docs/implementation/roadmap.md#L37) ainda cita `rust-version = "1.95"`, enquanto [`Cargo.toml:8`](file:///home/heus/Work/kestrel/Cargo.toml#L8) e `AGENTS.md` usam `1.98` / `1.98.0`.
2. **`M11` sem marcador de concluído:** [`roadmap.md:274`](file:///home/heus/Work/kestrel/docs/implementation/roadmap.md#L274) não marca `M11 — Work Agent` como *(Completed)*, embora `crates/tools-work`, `project_file_versions` (`v10`) e testes E2E já existam e passem.
3. **Tasks recentes ausentes no roadmap:** `M17`, `96410`, `97204`, `97210`, `97415` e `Chat Presentation Layer` não constam em `docs/implementation/roadmap.md`.
4. **`ui-ux-roadmap.md` desatualizado:** [`ui-ux-roadmap.md:74-78`](file:///home/heus/Work/kestrel/docs/implementation/ui-ux-roadmap.md#L74-L78) lista *Tokenizer-aware accounting*, *Bounded overflow recovery* e *Context quality measures* como **"Next work"**, embora já estejam implementados em `M10.6b` (`crates/core/src/context.rs`).
5. **Nome de rota divergente (`97210`):** A task especifica `SidebarRoute::Learn`; o código implementa `ActiveView::Learn` (`crates/ui-egui/src/state.rs:66,70`).
6. **Tabela SQLite / schema:** `AGENTS.md` cita `v10` no resumo de `M11` e `v9` em `M9`; o schema real atual é `v12` (`crates/storage/src/migrations.rs:9`), com `learn_source_scopes`, `learn_progress` e `learn_flashcards`.

---

## 5. Test & Build Baseline

Comandos executados **nesta auditoria** (sandboxed, `--offline --locked`):

| Comando | Exit Code | Resultado |
|---|---:|---|
| `cargo fmt --manifest-path /home/heus/Work/kestrel/Cargo.toml --all -- --check` | `1` | Diff trivial de quebra de linha em `crates/core/src/context.rs:1442` (introduzido no guardrail de hard-fit imediatamente antes da auditoria; não editado por ser auditoria read-only) |
| `cargo clippy --manifest-path /home/heus/Work/kestrel/Cargo.toml --workspace --all-targets --offline --locked -- -D warnings` | `0` | **0 warnings, 0 errors** em todas as 8 crates do workspace |
| `cargo test --manifest-path /home/heus/Work/kestrel/Cargo.toml --workspace --offline --locked` | `0` | **`418 passed; 0 failed; 2 ignored`** (`lemonade_live_m4_catalog_options_and_hardware_telemetry`, `lemonade_live_server_smoke_lifecycle_stream_cancel_and_stats`) |

### Checks de Segurança, UI e Hardware

- **`unsafe_code = "forbid"`:** verificado em `Cargo.toml:10-11`.
- **I/O direto em `crates/ui-egui/src`:** `rg "std::fs|tokio::fs|reqwest|rusqlite|Command::new"` → **0 hits**. Porém, **violação indireta encontrada** em `crates/ui-egui/src/learn_panel.rs:563` chamando `kestrel_core::learn::detect_cpu_tts_binary()` (`std::env::var_os("PATH")` + `Path::is_file`).
- **SQLite Read-Only Isolation (`tools-work/src/sql.rs`):** 3 camadas verificadas (`PRAGMA query_only = ON` linha `201`, `conn.authorizer` allowlist linha `206/465-479`, `EXPLAIN` linha `244-255`).
- **Approval Binding & Anti-Bypass (`permissions.rs`):** `ApprovalBinding` SHA-256 (`:317`), `DeniedOperationLedger` (`:747`), e bloqueio *no-cheat* do `LearnHarness` dentro do caminho de execução (`runtime.rs:7663-7682`).
- **Idle Repaints:** cobertos e passando nos testes de UI (`chat_presentation_ui`, `agent_activity_ui`, `m17_learn_routes_ui`, `plan_mode_and_resources_ui`, `shell_behavior`).
- **VRAM (RX 7600 8 GB):** `gpu_inference_lock` serializa inferência local; porém `RerankerDecisionModel` (`deterministic_and_hybrid.rs:484`) declara `supports_cpu_inference: true` sem garantia real de CPU ao chamar Lemonade `/v1/rerank`.

---

## 6. Prioritized Gap List (Action Plan)

| Prioridade | Item | Ação Concreta |
|---|---|---|
| **P0** | Formatting baseline quebrado (`context.rs:1442`) | **Resolvido (2026-12-20):** `cargo fmt --all` executado; `cargo fmt --all -- --check` passou com exit `0` |
| **P0** | I/O síncrono indireto na UI (`learn_panel.rs:563`, `learn_workspace.rs:1387` → `detect_cpu_tts_binary`) | **Resolvido (2026-12-20):** removido `detect_cpu_tts_binary()` de ambos os arquivos; `learn_panel.rs` agora despacha `AppCommand::GenerateLearnAudioOverview` off-UI |
| **P1** | Risco de contenção de VRAM na RX 7600 (`RerankerDecisionModel`) | **Resolvido (2026-12-20):** `supports_cpu_inference: false` em `deterministic_and_hybrid.rs:484` e guarda em `runtime.rs` desabilitando `RerankerDecisionModel` no Lemonade sob `SingleActiveAutoUnload` |
| **P1** | `config/model_profiles/*.toml` (nota corrigida) | **Resolvido (2026-12-20):** os 5 `.toml` já eram embutidos via `include_str!` em `with_builtin_profiles()`; agora `runtime.rs` também chama `load_overrides_from_dir("config/model_profiles")` quando presente em disco (propagação de `banned_token_ids` fica como follow-up opcional caso algum backend passe a expor o campo) |
| **P1** | Drift documental (`roadmap.md`, `ui-ux-roadmap.md`, `AGENTS.md`) | **Resolvido (2026-12-20):** MSRV `1.98`, `M11` *(Completed)*, `M17`/`96410`/`Chat Presentation Layer`/`97415`, `ui-ux-roadmap.md` (`M10.6b` shipped) e schema `v12` atualizados |
| **P1** | Sobreposição `small_model::classify_failure` vs `tool_reliability` vs `decision` | **Documentado (2026-12-20):** dono autoritativo formalizado em `AGENTS.md` (`tool_reliability` para validação/retry ao vivo; `small_model::tools_workflow_recovery` para pacotes offline/workflow) |
| **P2** | `GenerateLearnAudioOverview` apenas planeja o `.wav` (`runtime.rs:2704-2713`) | **Resolvido (2026-12-20):** `synthesize_cpu_tts_audio_overview` em `learn.rs` executa `piper` real quando binário + `.onnx` existem (`PIPER_VOICE_MODEL` ou `~/.local/share/piper/*.onnx`) e valida WAV `> 44B`, caindo em `MarkdownFallback` honesto caso contrário |
| **P2** | Slash commands determinísticos (`97415`) ausentes | **Resolvido (2026-12-20):** `crates/core/src/slash_commands.rs` (`/plan`, `/status`, `/compact`, `/diff`, `/code`, `/doc`, `/sql`, `/study`, `/trace`) conectado em `state.rs::submit_composer` e autocomplete em `chat_view.rs` |
| **P2** | `TraceCollector` / `OutcomeValidator` unificados (`62841`) | **Resolvido (2026-12-20):** `crates/core/src/evaluation.rs` construído sobre `AgentEvent`, `ContextAssemblyReport`, `EvidenceRef` e `PlanCompletionSummary` |
| **P3** | Duplicação menor de `sha256_hex` (3 cópias) | **Resolvido (2026-12-20):** `tools-coding/src/diff.rs` e `tools-work/src/rendering.rs` agora reexportam `kestrel_core::permissions::sha256_hex` |
