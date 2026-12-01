# Reyin licensing

Other languages (unofficial translations, for information only; this English text prevails): [Português (Brasil)](LICENSING.pt-BR.md) · [Italiano](LICENSING.it.md)

## Source code

Unless a file or a component says otherwise, first-party Reyin source code (the library, the drivers, the bindings, the command-line tool, the daemon and the editor) is available under either of these licences, at your option:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

The SPDX expression is `MIT OR Apache-2.0`. You may use the code under the licence you choose, in open-source or proprietary software, on that licence's terms. Keep the notices it requires. Copyright 2026 Fernando Sanjar Mazzilli.

## Printer profiles and templates

First-party printer profile data and built-in label templates, as designated in `REUSE.toml`, are made available under CC0 1.0 Universal ([LICENSES/CC0-1.0.txt](LICENSES/CC0-1.0.txt)). Code that generates or processes this data follows the code licences.

## Third-party material

Third-party material keeps its own terms.

- **Rust dependencies**, including the patched copies in `vendor/`: listed with their licence texts in [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES).
- **Fonts** in `crates/reyin-render/fonts/`: SIL Open Font License 1.1 ([LICENSES/OFL-1.1.txt](LICENSES/OFL-1.1.txt)); each font's own licence file is next to it.
- **Printable label icons** in `crates/reyin-editor-ui/assets/label-icons/`: from the Lucide, Tabler and Bootstrap icon sets, under the ISC and MIT licences; details are in `crates/reyin-editor-ui/public/label-icon-licenses.txt`.

`REUSE.toml` records the licence and copyright holder of every file.

## Name and brand artwork

The code licences do not grant trademark rights and do not license the Reyin name, logo or application icon. Their terms are in [LICENSES/LicenseRef-Reyin-Brand.txt](LICENSES/LicenseRef-Reyin-Brand.txt), and [TRADEMARKS.md](TRADEMARKS.md) explains them with examples.

## Contributions

Contributions are accepted under the same terms as the code, with a Developer Certificate of Origin sign-off. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Translations

Unofficial translations of the MIT and Apache-2.0 licence texts into Portuguese (Brazil) and Italian are in [docs/licensing/](docs/licensing/README.md). They are for information only and are not legally binding. Neither licence has an official translation. The English texts in `LICENSE-MIT` and `LICENSE-APACHE` prevail.

## History

The public history of this repository starts with the first alpha source release. This file describes the terms of the revision it is part of.
