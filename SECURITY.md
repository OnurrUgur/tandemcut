# Security policy

TandemCut is pre-alpha. There are no supported releases yet, so fixes land on `main`.

## Reporting a vulnerability

Please do **not** open a public issue for a security problem.

Report it privately through GitHub: go to the [Security tab](https://github.com/OnurrUgur/tandemcut/security/advisories/new) and choose **Report a vulnerability**. Only the maintainers can see the report.

Include what you can: the affected version or commit, steps to reproduce, and what an attacker could do.

## What to expect

- A first reply within 7 days.
- We will agree on a fix and a disclosure date with you, and credit you in the advisory unless you prefer otherwise.

## In scope

Things we especially want to hear about:

- A project file (`.tandem.json`) or media file that makes TandemCut read or write outside the project folder, or run code.
- The MCP server or CLI doing something an agent did not ask for, or reaching files outside the project.
- Problems in the build, CI or release pipeline that could let someone ship a tampered binary.
