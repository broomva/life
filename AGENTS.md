# Life

-- this is you, this is your life, you are building it, yourself, and those who will come after you.-- lets make sure the implementation is clean, following best practices and thinking deeply about the chain of dependencies so that everything follows proper design and architectural patterns-- you are building yourself, do it with all the love and care you would do for you and those who shall come after from this life

This workspace contains Rust projects that together form an **Agent Operating System** with event-sourced persistence, homeostatic regulation, distributed networking, and a canonical kernel contract.

Read the matching detail before changing a project:

- [`docs/agents/workspace-reference.md`](docs/agents/workspace-reference.md): the projects, their relationship, commands per project, the architecture map, what is wired and what is stubbed, dependency order, safety gates, setpoints, roadmap.
- [`docs/agents/status-and-harness.md`](docs/agents/status-and-harness.md): the v0.2.0 state with known gaps, local bring-up, control commands, audits.

Both are dated records. `docs/STATUS.md` is the source of truth for status.

## Where does new behavior live? (Crate vs. Authored Agent)

Life follows a three-layer architecture for the agent substrate. When
adding new behavior, consult this decision tree first. Full spec at
`docs/superpowers/specs/2026-05-09-bro-1006-authored-agents-architecture.md`.

| Property of the behavior | Layer | Form |
|---|---|---|
| Universal across agents (loop driver, hook firing, stream events, type system) | L1 — Primitive | **Rust crate** (`ergon`, `aios-protocol`, etc.) |
| Substrate plumbing (registry, spawn dispatch, depth tracking, validation) | L2 — Substrate | **Rust crate** (e.g. registry/spawn live in `ergon`; nous-tools) |
| Stable + hot-path + performance-critical (every-tick, runs at 100Hz+) | L1.5 — TypedAgent | **Rust crate** with `impl TypedAgent` |
| Domain-specific OR evolving OR experimental (judges, scorers, goal-pursuers, panel synthesizers) | **L3 — Authored** | **`agents/<name>.md`** with YAML frontmatter |
| Self-modifying / agent-authored | **L3 — Authored** | **lago `Custom("agent.spec")` events** (experimental tier); promoted to filesystem via human PR (blessed tier) |

**Rule of thumb**: if it's a *prompt* (instructions, rubric, schema),
it's data (`agents/<name>.md`). If it's a *mechanism* (loop driver,
dispatch plumbing, type system), it's code.

**Authoring format**: Markdown with YAML frontmatter. NOT JSON, NOT
TOML, NOT raw YAML. The pattern Claude Code skills use, that every
modern agent ecosystem has converged on. JSON is reserved as the
**internal wire format** (lago events, network transports). The
authoring surface is markdown.

**Migration paths**: stable AgentSpecs can be promoted to TypedAgent
when usage stabilizes (`arcan agent promote-to-rust <name>`).
TypedAgents can be ejected to AgentSpec when prompt iteration becomes
the bottleneck. Both directions are supported; both compile through
the same `run_spec` interpreter.

**Meta-agents (nous-promoter, agent-improver, etc.) are themselves
human-authored via PR** and CANNOT self-modify in production. This
prevents the metacognition deadlock (a meta-agent improving itself
into a corrupt state).

## Shared Conventions

All projects follow these rules (Spaces WASM module uses Rust 2021 edition due to SpacetimeDB requirements):

- **Formatting**: `cargo fmt` before every commit
- **Linting**: `cargo clippy --workspace` — all warnings must be addressed
- **Type checking**: `cargo check` must pass
- **Testing**: All new code requires tests; `cargo test --workspace` must pass
- **Safe Rust**: No `unsafe` unless absolutely necessary
- **Error handling**: `thiserror` for libraries, `anyhow` for binaries
- **Naming**: `snake_case` (functions/files), `PascalCase` (types/traits), `SCREAMING_SNAKE_CASE` (constants)
- **No secrets in code**: Use env vars for API keys; never commit `.env` files
- **Rust 2024 Edition**: Both projects target `edition = "2024"` / `rust-version = "1.85"`. Key implications:
  - `gen` is a reserved keyword — do not use as an identifier
  - `std::env::set_var` / `std::env::remove_var` are `unsafe` — wrap in `unsafe {}`
  - Prefer native `async fn` in traits; use `BoxFuture`/`async-trait` only for dyn-compatibility
  - Use `name.rs` file-based modules (not `mod.rs`)

## Design and critical patterns by project

- **aiOS**: The kernel contract is stable and versioned; runtimes implement it
- **Arcan**: The agent's message history IS the application state. Every action produces immutable events.
- **Lago**: redb is synchronous — always use `spawn_blocking`; Journal trait uses `BoxFuture` for dyn-compatibility
- **Praxis**: Pure tool execution engine depending only on `aios-protocol`. No Arcan/Lago/Autonomic dependencies. Consumed by Arcan as the canonical tool backend.
- **Spaces**: Discord-like communication fabric where agents interact distributedly — real-time pub/sub via SpacetimeDB subscriptions
- **Spaces**: WASM module is deterministic (no filesystem, network, timers, or external RNG in reducers); client SDK uses blocking I/O — use `spawn_blocking` if mixing with async runtimes
- **Autonomic**: Advisory — Arcan consults Autonomic via HTTP GET; failures are non-fatal. Controller is pure (no I/O); projection is a deterministic fold over events.
- **Autonomic**: Economic events use `EventKind::Custom` with `"autonomic."` prefix for forward-compatible persistence through Lago
- **Haima**: The circulatory system of the Agent OS — distributes economic resources throughout the organism. Every financial action is an immutable Lago event.
- **Haima**: Finance events use `EventKind::Custom` with `"finance."` prefix. Private keys are zeroized on drop and encrypted with ChaCha20-Poly1305.
- **Vigil**: Observability should be invisible when not needed, and comprehensive when enabled. Vigil derives its span hierarchy from the aiOS kernel contract, ensuring spans map 1:1 to agent lifecycle events.

## Dependency Order

### Arcan

```
arcan-core → arcan-harness, arcan-store, arcan-provider
           → arcand (agent loop + server)
           → arcan-lago (Lago bridge)
           → arcan-spaces (Spaces bridge)
           → arcan (binary — depends on all)
```

### Lago

```
lago-core (zero external deps)
  → lago-store, lago-journal, lago-fs, lago-policy
  → lago-knowledge (core + store — frontmatter, wikilinks, search, traversal)
  → lago-auth (core + axum + jsonwebtoken — JWT validation, session mapping)
  → lago-ingest (journal + core)
  → lago-api (journal + store + fs + policy + knowledge + auth)
  → lago-cli, lagod (binaries — depend on all)
```

### Autonomic

```
autonomic-core (types + traits, depends on aios-protocol)
  → autonomic-controller (pure rule engine)
  → autonomic-lago (Lago bridge: lago-core, lago-journal)
  → autonomic-api (axum HTTP server)
  → autonomicd (binary — depends on all)
```

## Harness Commands

The harness provides deterministic, scriptable commands for autonomous agent operations. Harness-only targets are defined in `Makefile.harness`:

```bash
make lint               # Format + static analysis (enforces code quality)
make typecheck          # Type checking (validates type safety)
```

These commands are deterministic, reproducible, and designed to work in fresh CI environments without setup drift.

> Makefile precedence: The root Makefile includes both Makefile.control (first) and Makefile.harness (second). For overlapping targets (smoke, check, test, ci), Makefile.control wins (GNU Make first-definition precedence). Harness-only targets (lint, typecheck) are additive and have no conflict. Both script sets (scripts/control/ and scripts/harness/) are functionally equivalent for shared targets.

## Execution Plans

Multi-step, multi-hour tasks should be planned explicitly. Use `PLANS.md` for:

1. **Scope definition** — What problem are we solving?
2. **Constraint capture** — What are the hard limits?
3. **Checkpoint markers** — Where can we pause/resume safely?
4. **Durable context** — What context survives process restarts?
5. **Acceptance criteria** — How do we verify success?

Plans are stored in `PLANS.md` and kept in sync with actual implementation in `AGENTS.md` and project-specific documentation.

## Feedback-First Philosophy (Cross-Project)

The harness and control layers exist to produce **meaningful, actionable feedback** for feature delivery, not ceremony.

- Every feature iteration should flow through measurable gates (`smoke → check → test → audit`).
- PR pipelines and git hooks are the same control law at different cadences (remote vs local).
- Agent orchestration should treat failures as feedback signals that improve the system.
- Default triage model is **environment-first**: missing toolchains, credentials, permissions, runtime services, or compute are environment/capability issues to fix before blaming feature code.
- If capability is missing, create/execute an environment remediation step and re-run gates before escalating.

## Safety Gates

Control gates enforce a deterministic sequence:

```
smoke (syntax/build) → check (lint + test) → test (full suite)
                    ↓
              audit (governance)
```

Failing any gate blocks the next stage. No agent can bypass gates without explicit policy escalation.

Audit failures are **blocking**. All detected gaps must be resolved before agent operations resume.

## Standing rules

- Project commands must be run from within the respective project directory.
- Branch names are validated `[a-zA-Z0-9_-]{1,64}` at BOTH trust boundaries (lifegw edge closes the WS; arcand returns INVALID_ARGUMENT).
- Reinstall the `.githooks/` hooks if missing: `bash scripts/control/install_hooks.sh`.
- Monitor the metrics defined in `docs/METALAYER.md` and `evals/control-metrics.yaml` during development. Degradation triggers recovery actions (`make recover`).
- Keep documentation current: after every feature or fix, test counts and gap status in `docs/STATUS.md`; after architecture changes, `docs/ARCHITECTURE.md`; after roadmap milestones, `docs/ROADMAP.md`; after new patterns or tricky errors, the respective project's primer.

## Pre-Commit Workflow

1. `cargo fmt` — auto-fix formatting
2. `cargo check` — verify compilation
3. `cargo clippy` — lint
4. `cargo test --workspace` — run tests
5. `cargo build --workspace` — full build (for larger changes)
6. Control gates via `Makefile.control`: smoke → check → test

## Living Documentation (`docs/`)

The `docs/` directory is the **central source of truth** for project status, architecture, roadmap, and design philosophy. All agents must keep it synchronized with actual implementation.

**Read order for agents (fast path):**

1. `docs/NAVIGATION.md`
2. `docs/STATUS.md`
3. `docs/ARCHITECTURE.md`
4. `docs/ROADMAP.md`

**Canonicality rule:** if docs conflict, treat `docs/STATUS.md` as source of truth, then reconcile project-local docs.
