# Licenze di Reyin

> **Traduzione non ufficiale, a solo scopo informativo.** In caso di divergenza prevale il testo inglese di [LICENSING.md](LICENSING.md).
>
> *Unofficial translation for information only. The English text in LICENSING.md prevails.*

Altre lingue: [English](LICENSING.md) · [Português (Brasil)](LICENSING.pt-BR.md)

## Codice sorgente

Salvo diversa indicazione in un file o in un componente, il codice sorgente proprio di Reyin (la libreria, i driver, i binding, lo strumento a riga di comando, il demone e l'editor) è disponibile, a scelta dell'utente, secondo una delle seguenti licenze:

- [Licenza MIT](LICENSE-MIT)
- [Apache License, versione 2.0](LICENSE-APACHE)

L'espressione SPDX è `MIT OR Apache-2.0`. È possibile usare il codice secondo la licenza scelta, in software open source o proprietario, alle condizioni di tale licenza. Vanno conservate le note che essa richiede. Copyright 2026 Fernando Sanjar Mazzilli.

## Profili di stampante e modelli

I dati propri dei profili di stampante e i modelli di etichetta inclusi, come designati in `REUSE.toml`, sono resi disponibili secondo la CC0 1.0 Universal ([LICENSES/CC0-1.0.txt](LICENSES/CC0-1.0.txt)). Il codice che genera o elabora tali dati segue le licenze del codice.

## Materiale di terzi

Il materiale di terzi conserva le proprie condizioni.

- **Dipendenze Rust**, comprese le copie modificate in `vendor/`: elencate, con i testi delle licenze, in [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES).
- **Font** in `crates/reyin-render/fonts/`: SIL Open Font License 1.1 ([LICENSES/OFL-1.1.txt](LICENSES/OFL-1.1.txt)); il file di licenza di ciascun font si trova accanto ad esso.
- **Icone stampabili per etichette** in `crates/reyin-editor-ui/assets/label-icons/`: dalle raccolte di icone Lucide, Tabler e Bootstrap, secondo le licenze ISC e MIT; i dettagli sono in `crates/reyin-editor-ui/public/label-icon-licenses.txt`.

Il file `REUSE.toml` registra la licenza e il titolare del copyright di ogni file.

## Nome e grafica del marchio

Le licenze del codice non concedono diritti di marchio e non danno in licenza il nome, il logo né l'icona dell'applicazione Reyin. Le relative condizioni si trovano in [LICENSES/LicenseRef-Reyin-Brand.txt](LICENSES/LicenseRef-Reyin-Brand.txt), e [TRADEMARKS.it.md](TRADEMARKS.it.md) le spiega con esempi.

## Contributi

I contributi sono accettati alle stesse condizioni del codice, con la firma del Developer Certificate of Origin. Si veda [CONTRIBUTING.md](CONTRIBUTING.md).

## Traduzioni

Traduzioni non ufficiali dei testi delle licenze MIT e Apache-2.0 in portoghese (Brasile) e in italiano si trovano in [docs/licensing/](docs/licensing/README.md). Hanno solo scopo informativo e non sono giuridicamente vincolanti. Nessuna delle due licenze ha una traduzione ufficiale. Prevalgono i testi inglesi di `LICENSE-MIT` e `LICENSE-APACHE`.

## Cronologia

La cronologia pubblica di questo repository inizia con la prima versione alfa del codice sorgente. Questo file descrive le condizioni della revisione di cui fa parte.
