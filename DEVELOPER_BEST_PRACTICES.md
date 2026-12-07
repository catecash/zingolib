# Developer best practices: zingolib

Read [Catecash developer best practices](https://github.com/catecash/.github/blob/main/docs/DEVELOPER_BEST_PRACTICES.md) first. Ask the coding agent for the full task list, review and split vague tasks into atomic leaves, and execute the approved dependency tree. For any build or test, instruct the agent to start it without active monitoring. The developer will prompt a result check; that check reports only passed, failed, or still running and triggers no follow-up action.

## Project checks

Run relevant Rust tests and `makers feature-sweep` before a push as required by `AGENTS.md`.

## Review and release

Review feature combinations, privacy paths, and mobile binding compatibility. Follow the repository’s changelog rules.

Follow this repository's upstream contribution and security policies. Coordinate Catecash-specific integration changes in the Catecash fork or consuming repository.

## Naming

Follow the repository's contribution and agent guidance for formatting, naming, and commits. In Rust, use `snake_case` for functions, modules, and variables; `PascalCase` for types and traits; and `SCREAMING_SNAKE_CASE` for constants. Preserve public names unless a reviewed migration is planned.

Use the shared [repository naming conventions](https://github.com/catecash/.github/blob/main/docs/REPOSITORY_NAMING.md). The shared naming document will be expanded as new conventions are defined. Read local `AGENTS.md` and `CONTRIBUTING.md` when present before editing.
