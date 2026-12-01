# Reyin documentation

| Section | Contents |
| --- | --- |
| [Guides](guides/README.md) | How to build and use the command-line tool, the Rust library, the bindings, the daemon and the services |
| [Getting started](guides/getting-started.md) | From a clean checkout to a print on the simulator |
| [Supported printers](guides/supported-printers.md) and the [printer index](guides/printer-index.md) | What has been tried on real devices, and the catalogue of known models |
| [Architecture overview](architecture/overview.md) | Layers, components and the main design choices |
| [Standards](standards/README.md) | Printer protocols, transports and file formats, and how Reyin implements them |
| [Platform and client support](interop.md) | What has been checked on which platform and print client |
| [Licence translations](licensing/README.md) | Unofficial Portuguese and Italian translations of the licence texts |

Security limitations that are known and open are in [KNOWN-ISSUES.md](../KNOWN-ISSUES.md).

## Identifiers in the source

Comments, test names and some pages cite short labels such as `DRV-10` or `LP-830`. Each one names a single rule the code must keep, so a test and the code it checks can point at the same rule. The labels are stable; the documents that define them are not part of this source release. The families are:

| Prefix | Area |
| --- | --- |
| `DRV-` | Printer drivers and the raw-command allow-lists |
| `CUR-` | Print queue and job recovery |
| `BAT-`, `C1-` | Batch printing: planning, ranking and the batch runner |
| `LP-` | Label packs |
| `F1-` to `F5-` | Tabular input, mapping presets, flow files, webhook delivery and the local control interface |
| `FL-`, `FF-` | Automation flows and the flow file |
| `WH-` | Webhook verification and delivery |
| `CA-` | The daemon's local control interface |
| `CH-` | The network channel policy (TLS, endpoints, certificate pins) |
| `DMN-` | The daemon |
| `MD-`, `RR-` | Design rules that apply across components |
| `AR-` | Known limits that are documented in [KNOWN-ISSUES.md](../KNOWN-ISSUES.md) |
