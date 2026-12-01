# Security policy

Reyin is alpha software maintained by one person. Security reports are welcome and are handled on a best-effort basis. There is no bug bounty.

## Report a vulnerability

Please do not open a public issue or pull request for a suspected vulnerability.

1. If the repository's Security tab shows a "Report a vulnerability" button, use it: GitHub's private vulnerability reporting keeps the report private.
2. Otherwise, or if you are unsure, write to contato@mazzilli.io with a subject that starts with `[security]`. This is a general contact address, so the subject prefix matters. Reports received by e-mail are kept private in the same way.

Encrypted e-mail is not offered during the alpha. If you need to send sensitive material, say so and a channel will be agreed.

Useful in a report: the version or commit, the platform, what an attacker needs, what they gain, and steps or a proof of concept. Do not include other people's personal data.

## What to expect

| Step | Target |
| --- | --- |
| Acknowledgement | within 7 days |
| First assessment | within 14 days |
| Fix or mitigation plan for a High or Critical problem | within 30 days |

These are targets, not guarantees.

## Disclosure

The default embargo is 90 days from the report. It ends earlier when a fix is released, and can be shortened if the problem is being exploited or extended by agreement. Fixes are prepared privately and published together with an advisory. Reporters are credited in the advisory unless they ask not to be.

## Supported versions

Only the latest alpha release receives fixes.

## Known issues

Security limitations that are already known and published are listed in [KNOWN-ISSUES.md](KNOWN-ISSUES.md). You do not need to report those again, but new information about them is welcome.

## Scope

In scope: the code in this repository. Out of scope: third-party printers' firmware, third-party services, and problems that need an attacker who already has administrator rights on the machine.
