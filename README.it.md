<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/icons/brand/reyin-lockup-dark.svg">
    <img src="packaging/icons/brand/reyin-lockup-light.svg" alt="reyin" width="320">
  </picture>
</h1>

> **Traduzione non ufficiale, a solo scopo informativo.** In caso di divergenza prevale il testo inglese di [README.md](README.md).

**Progetta e stampa etichette termiche perfette, punto per punto.**

Reyin (热印, "stampa a caldo") è un insieme di strumenti liberi e open source per creare, modificare e stampare etichette termiche. Usa l'editor di etichette Reyin per impaginare un'etichetta e stamparla, partendo da modelli pronti per gli usi più comuni, oppure riempi un intero lotto da un foglio di calcolo. Se sei uno sviluppatore, usa le librerie di Reyin per aggiungere la creazione e la stampa di etichette alla tua applicazione.

[English](README.md) · [Português (Brasil)](README.pt-BR.md)

> **Questa è una prima versione alfa (`v0.1.0-alpha.4`).** Funziona, ma è giovane: la maggior parte del comportamento delle stampanti è stata provata sul simulatore di stampante di Reyin e non su dispositivi reali, e formati e interfacce possono ancora cambiare. [KNOWN-ISSUES.md](KNOWN-ISSUES.md) (in inglese) elenca ciò che sappiamo. Commenti e segnalazioni sulle stampanti sono i benvenuti.

## Che cosa fa Reyin

- **Creare e modificare etichette.** L'editor di etichette Reyin (`crates/reyin-editor-core`, `crates/reyin-editor-ui`) permette di disegnare etichette con testo, codici a barre, codici QR, immagini e forme, da zero o a partire dai modelli inclusi, e di compilarle con dati tabellari, per esempio file CSV.
- **Stampare etichette con stampanti termiche.** Reyin pilota stampanti per etichette che usano ZPL, TSPL, ESC/POS, EPL, CPCL e i protocolli Brother QL, Brother P-touch, DYMO LabelWriter e Niimbot, tramite USB, Bluetooth e rete. Lo strumento a riga di comando `reyin` (`bins/reyin-cli`) e il servizio locale `reyind` (`bins/reyind`) stampano etichette singole e in serie.
- **Integrare la stampa di etichette in altri programmi.** La libreria Rust `reyin` (`crates/reyin`), l'interfaccia C (`crates/reyin-ffi`) e i binding per Node.js, Python e Dart/Flutter (`bindings/`) mettono a disposizione degli sviluppatori il motore di rendering, i driver di stampa, i modelli, i codici QR e l'unione dei dati.

La copertura dei dispositivi non è uniforme. La guida alle [stampanti supportate](docs/guides/supported-printers.md) (in inglese) indica che cosa è stato provato su un dispositivo reale e che cosa è stato eseguito solo con il simulatore.

## Scaricare, compilare ed eseguire

Reyin è distribuito come codice sorgente. Una versione può allegare anche binari già compilati: un'app macOS non firmata (si veda sotto), la libreria C per Linux (`.so` con il suo header) e l'editor desktop per Linux. Per questa versione alfa non esistono programmi di installazione, binari firmati, binari per Windows né file di app per telefono. I crate Rust sono pubblicati su crates.io a partire dalla alfa.2 (le note di rilascio dicono se questa versione vi si trova); i pacchetti per npm, PyPI e pub.dev non sono ancora pubblicati.

1. **Ottenere il codice sorgente.** Clonare il repository. Quando una versione sarà pubblicata, il suo archivio del codice sorgente si potrà scaricare anche dalla [pagina delle versioni](https://github.com/Ayni-Commons/reyin/releases).

   ```sh
   git clone https://github.com/Ayni-Commons/reyin.git
   cd reyin
   ```

2. **Installare Rust.** Usare [rustup](https://rustup.rs/); la versione della toolchain è fissata in `rust-toolchain.toml` ed è selezionata automaticamente.

3. **Compilare lo strumento a riga di comando e stampare sul simulatore** (non serve una stampante):

   ```sh
   cargo build --release --locked -p reyin-cli
   ./target/release/reyin --version
   ./target/release/reyin --sim discover
   ./target/release/reyin --sim print --wait --media 4x6 tests/fixtures/inputs/gradient_400x300.png
   ```

4. **Compilare l'editor di etichette** (desktop):

   ```sh
   cargo run --release --locked -p reyin-editor-ui --features desktop
   ```

   Su Linux la compilazione richiede i pacchetti di sviluppo della propria distribuzione per WebKitGTK 4.1, GTK 3, libxdo, D-Bus, udev e OpenSSL. Su Debian e Ubuntu (l'elenco usato per compilare le release, su Debian 12):

   ```sh
   sudo apt install build-essential pkg-config clang cmake libwebkit2gtk-4.1-dev libgtk-3-dev libxdo-dev libdbus-1-dev libudev-dev libssl-dev
   ```

La guida [Getting started](docs/guides/getting-started.md) (in inglese) prosegue da qui. Al momento non è attiva un'integrazione continua ospitata per questo repository; i controlli sono locali, si veda [CONTRIBUTING.md](CONTRIBUTING.md) (in inglese). La documentazione tecnica è in inglese.

## Editor Linux precompilato

L'editor Linux allegato a una release è compilato per x86_64 e aarch64 e richiede glibc 2.35 o successiva e una sessione grafica desktop. Richiede inoltre tre librerie di runtime: WebKitGTK 4.1, GTK 3 e libxdo 3. Le installazioni desktop hanno spesso le prime due; le installazioni minime e da server di solito non ne hanno nessuna, e i pacchetti di GTK e WebKitGTK non installano libxdo. La libreria C per Linux richiede solo glibc 2.34 o successiva.

### Promemoria per Linux

| Distribuzione | Installare le librerie di runtime |
|---|---|
| Debian 12 e 13, Ubuntu 22.04 e 24.04 | `sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0 libxdo3` |
| Fedora 42 | `sudo dnf install webkit2gtk4.1 gtk3 libxdo` |
| Arch Linux, openSUSE Tumbleweed | Non supportate dall'editor precompilato: forniscono libxdo 4, mentre l'editor richiede libxdo 3. [Compilare dai sorgenti](#scaricare-compilare-ed-eseguire). |
| Debian 11, Ubuntu 20.04 e altri sistemi con glibc precedente alla 2.35 | Troppo vecchi per l'editor precompilato. [Compilare dai sorgenti](#scaricare-compilare-ed-eseguire). |

Su ogni sistema supportato elencato i pacchetti sono stati installati e `ldd` ha trovato tutte le librerie di cui l'editor e la libreria C hanno bisogno, su x86_64 e aarch64; l'editor è stato anche avviato su Debian 13. Altre distribuzioni e derivate possono chiamare i pacchetti in modo diverso.

```sh
# Controllare la versione di glibc (la prima riga deve indicare 2.35 o successiva)
ldd --version

# Verificare i file scaricati, nella cartella che li contiene insieme a SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS

# Estrarre e avviare (sostituire <version> e <arch> con quelli del file)
tar -xzf reyin-editor-<version>-linux-<arch>.tar.gz
./reyin-editor-<version>-linux-<arch>/reyin-editor

# Elencare le librerie che mancano ancora (nessun output: non manca nulla)
ldd ./reyin-editor-<version>-linux-<arch>/reyin-editor | grep "not found"
```

| Se l'editor si ferma con | Fare così |
|---|---|
| `libxdo.so.3: cannot open shared object file` | Installare `libxdo3` (Debian, Ubuntu) o `libxdo` (Fedora). |
| `libwebkit2gtk-4.1.so.0` o `libgtk-3.so.0: cannot open shared object file` | Installare i pacchetti di WebKitGTK 4.1 e GTK 3 indicati nel promemoria. |
| `` version `GLIBC_2.35' not found `` | Il sistema è troppo vecchio per l'editor precompilato; compilare dai sorgenti. |
| `Failed to initialize GTK` | Manca una sessione grafica. Avviare l'editor da una sessione desktop. Per provarlo su una macchina senza schermo, installare `xvfb` (Debian, Ubuntu) o `xorg-x11-server-Xvfb` (Fedora) ed eseguirlo con `xvfb-run -a ./reyin-editor-<version>-linux-<arch>/reyin-editor`. |

## Build macOS non firmata

L'app macOS allegata a una versione ha solo una firma ad hoc e **non è notarizzata** da Apple, perciò è indicata come non firmata. Gatekeeper ne blocca il primo avvio.

1. Prima di aprirla, verificare il file scaricato con i checksum SHA-256 pubblicati insieme alla versione: `shasum -a 256 <file>`.
2. Estrarre il file scaricato, poi spostare `Reyin.app` in `/Applications` e provare ad aprirla una volta.
3. Aprire **Impostazioni di Sistema > Privacy e sicurezza** e scegliere **Apri comunque** accanto al messaggio su Reyin. Il testo esatto e la posizione cambiano a seconda della versione di macOS.

Questo salta il controllo di Gatekeeper, quindi farlo solo dopo che il checksum corrisponde. In alternativa, rimuovere l'attributo di quarantena dal Terminale: `xattr -dr com.apple.quarantine /Applications/Reyin.app`.

## Dove proseguire

| Se si vuole | Leggere |
| --- | --- |
| Usare la CLI, la libreria Rust, i binding o il demone | [Guide](docs/guides/README.md) e il [promemoria](docs/guides/reyin-cheatsheet.svg) |
| Capire il sistema | [Indice della documentazione](docs/README.md) e la [panoramica dell'architettura](docs/architecture/overview.md) |
| Capire un protocollo o un formato di file | [docs/standards/](docs/standards/README.md) |
| Trovare o segnalare un modello di stampante | [Indice delle stampanti](docs/guides/printer-index.md) |
| Contribuire | [CONTRIBUTING.md](CONTRIBUTING.md) |
| Segnalare un problema di sicurezza | [SECURITY.md](SECURITY.md) |

## Chi crea Reyin

Reyin è creato e mantenuto da **Fernando Sanjar Mazzilli** e pubblicato sotto l'organizzazione [Ayni Commons](https://github.com/Ayni-Commons) su GitHub. Per un saluto, una domanda o una richiesta di permesso: contato@mazzilli.io.

## Licenza

Il codice di Reyin è libero da usare, modificare e condividere, a tua scelta, con la [Licenza Apache 2.0](LICENSE-APACHE) o la [Licenza MIT](LICENSE-MIT). Copyright 2026 Fernando Sanjar Mazzilli. I profili delle stampanti e i modelli inclusi sono di pubblico dominio (CC0-1.0). Font, icone e dipendenze modificate inclusi mantengono le proprie licenze: vedi [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) e [LICENSING.it.md](LICENSING.it.md).

Traduzioni non ufficiali, a scopo informativo: i testi delle licenze sono in [docs/licensing/](docs/licensing/README.md).

## Il nome e il logo Reyin

Puoi dire che il tuo progetto funziona con Reyin, scriverne e condividere copie non modificate con il nome Reyin. Il nome Reyin™, il logo e l'icona dell'app appartengono a Fernando Sanjar Mazzilli e non sono coperti dalle licenze del codice, perché tutti possano sempre distinguere il Reyin ufficiale da altre versioni. Se pubblichi una tua versione modificata, dalle un nome e un'icona propri. Non sei sicuro che il tuo uso vada bene? Chiedi pure a contato@mazzilli.io. Dettagli: [TRADEMARKS.it.md](TRADEMARKS.it.md).
