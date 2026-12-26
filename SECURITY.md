# Security Policy

## Supported versions

Only the latest release receives security fixes.

## Reporting a vulnerability

Please do not open a public issue for security problems.

Report them privately through
[GitHub Security Advisories](https://github.com/BBguss/nousort/security/advisories/new).
Include the nousort version, your Windows version, the steps to reproduce, and the impact you expect.

You should get a reply within 7 days. Once a fix is released, the advisory is
published with credit to you, unless you prefer to stay anonymous.

## Scope

These areas are especially relevant:

- **Files that end up in the wrong place:** a file name, rule or link that makes
  nousort move, overwrite or remove something outside the watched folders and rule destinations.
- **The settings window**, which runs in WebView2 and talks to the app.
- **Commands** that other programs can send to a running nousort.
