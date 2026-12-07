# Codex quick start: Zingo wallet library and CLI

## Start with Codex

Open this repository as the Codex workspace and ask Codex to read `AGENTS.md` (if present), `README.md`, and this guide. Tell it your operating system, target network, and whether you want a local preview or a hosted instance. Let it inspect the current branch, available tools, and configuration before it changes anything. Ask it to report the commands it ran and the observed result.

## Credentials

Give Codex **paths and variable names**, never secret values in a prompt. Put API keys, RPC cookies, OAuth credentials, wallet material, and SSH keys in ignored local files or restricted host secret storage. If a service needs a secret, mount a read-only file from outside the Docker build context. Keep server-side secrets out of Git, image layers, build arguments, and container environment variables. Client API keys embedded in browser or mobile builds can be extracted by users; use only keys intended for public clients. Public payout and receiving addresses are configuration, not private keys. Have Codex check tracked and staged files for secrets before any commit or push.

## Install and verify

Use the pinned Rust toolchain, follow existing `AGENTS.md`, and read `README.md` plus `bin/cli/README.md`. Build or test the relevant Cargo package before using the CLI.

## Configuration for this repository

The library build needs no project API key. Use a private local wallet store and restricted config for any live CLI test; never share seed phrases or spending keys in prompts.

## Launch and monitor

This is a library and CLI, not a hosted node. A wallet client connects to a separate Zaino/Zebra service. For service operations use those repositories and monitor their endpoints.

## Prompt to give Codex

> Build the relevant Zingolib crate and CLI, run focused tests, then explain how to connect a test wallet to my local indexer without printing its seed.

Ask Codex to state the target repository, branch, network, and proposed changes before any push or hosted deployment. For production, have it follow the repository’s release runbook and verify the running instance after the change.
