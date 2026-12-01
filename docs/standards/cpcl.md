# CPCL (Comtec Printer Control Language) and SGD

| | |
| --- | --- |
| Implemented in | `reyin-driver-cpcl`, `reyin-sim` |
| Reference | Zebra "CPCL Programming Guide" (mobile printers) and "Set-Get-Do (SGD) Command Reference". |

## Label session

```text
! {offset} {horiz dpi} {vert dpi} {height} {qty}     session header (offset 0)
PAGE-WIDTH {dots}  (or PW)
CONTRAST {0..3}
TONE {-99..200}
SPEED {0..5}
GAP-SENSE | BAR-SENSE | JOURNAL
CG {width bytes} {height} {x} {y} {binary}           compressed graphics (binary)
EG {width bytes} {height} {x} {y} {hex}              expanded graphics (hex)
FORM                                                  feed to top of next form
PRINT                                                 end of session, print
```

Lines end with CR LF. 1 bits print black in `CG`/`EG`.

## SGD (Set-Get-Do)

`! U1 getvar "name"` CR LF → reply `"value"`; `! U1 setvar "name" "value"`; `! U1 do "name" "value"`.

| Variable | Use |
| --- | --- |
| `device.languages` | identify CPCL/ZPL capability |
| `device.product_name` | model |
| `head.latch` | `ok` / `open` |
| `media.status` | `ok` / `out` |
| `power.percent_full` | battery |
| `device.reset` (do) | reset |

Names vary by firmware; **Verify** on a lab ZQ printer and record actual names in the profile.
