# Developer onboarding: zingolib

## Start here

This repository contains the rust light wallet sdk and cli. Start with [README](README.md) for the current behavior and operating instructions. Read any local `AGENTS.md`, `CONTRIBUTING.md`, `CODEX.md`, and security guidance before changing code. This workspace contains independent Git repositories; run Git commands inside this repository.

Use the pinned Rust toolchain. Read [AGENTS.md](AGENTS.md), [CONTEXT.md](CONTEXT.md), and [README](README.md).

## Shared development workflow

Follow the [Catecash development workflow](https://github.com/catecash/.github/blob/main/docs/DEVELOPMENT_WORKFLOW.md) for project item selection, solution and step planning, parallel work, verification, pushes, and status updates. Apply the repository-specific checks and release instructions below.

## Local verification

Run relevant Rust tests and `makers feature-sweep` before a push as required by `AGENTS.md`.

## Naming conventions

Follow the repository's contribution and agent guidance for formatting, naming, and commits. In Rust, use `snake_case` for functions, modules, and variables; `PascalCase` for types and traits; and `SCREAMING_SNAKE_CASE` for constants. Preserve public names unless a reviewed migration is planned.

## Review and release

Review feature combinations, privacy paths, and mobile binding compatibility. Follow the repository’s changelog rules.

Follow this repository's upstream contribution and security policies. Coordinate Catecash-specific integration changes in the Catecash fork or consuming repository.
