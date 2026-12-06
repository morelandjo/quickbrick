# Security policy

## Supported versions

Only the latest commit on `main` is supported. There are no released versions yet.

## Reporting a vulnerability

Please use GitHub's private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue for security problems.

## Scope

In scope: the desktop app, the CLI, file parsers (for example LDraw files from untrusted sources), and the MCP server. The MCP server exposes model editing to local agents, so issues such as unintended file access, unauthenticated network exposure, or tool calls that exceed their documented effect are security bugs.
