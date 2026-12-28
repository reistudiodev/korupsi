# Security Policy

Korupsi runs coding agents that can read files, run commands and reach the
network on your machine, and it sandboxes plugins and untrusted workspaces.
We take reports about any of that seriously.

## Reporting a vulnerability

Please **don't open a public issue**. Report it privately, either:

- through GitHub: on this repository's **Security** tab, choose
  **Report a vulnerability**; or
- by email to **reizha@reistudio.dev**.

Include what you can of:

- what the issue is and what an attacker could do with it;
- the steps or a small proof of concept to reproduce it;
- the Korupsi version (or commit), your OS, and which plugin or engine is
  involved.

We'll acknowledge your report within a few days, keep you updated while we
work on a fix, and credit you when the fix is released unless you'd rather
stay anonymous. Please give us a reasonable time to fix it before you
disclose it publicly.

## Supported versions

Korupsi is in early development; fixes go into the latest release and the
`main` branch.

## Scope

In scope: the desktop app, the plugin host and its sandbox, the bundled
plugins (Makelar Code, Korupsi Bot, language plugins), Isolation Mode, the
daemon, the mobile app and its pairing bridge, and the build and release
scripts in this repository.

Out of scope: vulnerabilities in the third-party agent CLIs Korupsi starts
(Claude Code, Codex, Gemini, Antigravity and others) or in model providers'
services; report those to their vendors. A prompt injection that only makes
an agent do something you then approve on an approval card is not in itself
a vulnerability; one that gets around those approvals, the sandbox or
Isolation Mode is.
