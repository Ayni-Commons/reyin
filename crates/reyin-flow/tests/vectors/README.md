# Flow format conformance vectors

Every flow and every payload in these folders is synthetic. Shop names, hosts such as
`evil.example`, aliases, order fields and the field names of third-party services are
invented or illustrative; none of it was taken from a real shop, account or person, and
no file claims to match a platform's real payloads.

| Folder | Contents |
|---|---|
| `valid/` | files that must parse and validate; V02 and V03 are shop-style examples |
| `invalid/` | the rejected-input list R01 to R51 (R36 withdrawn): one file each plus `*.expect.json` with the first issue's code and pointer |
| `invalid_extra/` | further rejected inputs found in review (credentials hidden next to placeholders, path rules for placeholder defaults, forbidden headers, reserved alias) in the same format |
| `canonical/` | inputs with the expected canonical bytes (`.canonical`) and SHA-256 (`.sha256`) |
| `migration/` | empty: format version 1 has nothing to migrate |

Files are byte-exact (see `.gitattributes`): some start with a byte order mark or hold
invalid UTF-8 on purpose.
