<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/icons/brand/reyin-lockup-dark.svg">
    <img src="packaging/icons/brand/reyin-lockup-light.svg" alt="reyin" width="320">
  </picture>
</h1>

> **Tradução não oficial, apenas para informação.** Em caso de divergência, prevalece o texto em inglês de [README.md](README.md).

**Crie e imprima etiquetas térmicas perfeitas, ponto a ponto.**

Reyin (热印, "impressão a quente") é um conjunto de ferramentas livres e de código aberto para criar, editar e imprimir etiquetas térmicas. Use o editor de etiquetas Reyin para montar uma etiqueta e imprimi-la, a partir de modelos prontos para usos comuns, ou preencha um lote inteiro a partir de uma planilha. Se você é desenvolvedor, use as bibliotecas do Reyin para adicionar a criação e a impressão de etiquetas ao seu próprio aplicativo.

[English](README.md) · [Italiano](README.it.md)

> **Esta é uma versão alfa inicial (`v0.1.0-alpha.4`).** Tudo funciona, mas ainda é jovem: a maior parte do comportamento das impressoras foi testada no simulador de impressora do Reyin, e não em equipamentos reais, e formatos e interfaces ainda podem mudar. [KNOWN-ISSUES.md](KNOWN-ISSUES.md) (em inglês) lista o que já sabemos. Comentários e relatos sobre impressoras são muito bem-vindos.

## O que o Reyin faz

- **Criar e editar etiquetas.** O editor de etiquetas Reyin (`crates/reyin-editor-core`, `crates/reyin-editor-ui`) permite desenhar etiquetas com texto, códigos de barras, códigos QR, imagens e formas, do zero ou a partir de modelos incluídos, e preenchê-las com dados tabulares, como arquivos CSV.
- **Imprimir etiquetas em impressoras térmicas.** O Reyin controla impressoras de etiquetas que usam ZPL, TSPL, ESC/POS, EPL, CPCL e os protocolos Brother QL, Brother P-touch, DYMO LabelWriter e Niimbot, por USB, Bluetooth e rede. A ferramenta de linha de comando `reyin` (`bins/reyin-cli`) e o serviço local `reyind` (`bins/reyind`) imprimem etiquetas avulsas e em lote.
- **Integrar a impressão de etiquetas a outros programas.** A biblioteca Rust `reyin` (`crates/reyin`), a interface C (`crates/reyin-ffi`) e os bindings para Node.js, Python e Dart/Flutter (`bindings/`) oferecem aos desenvolvedores o renderizador, os drivers de impressora, os modelos, os códigos QR e a mesclagem de dados.

A cobertura de equipamentos é desigual. O guia de [impressoras compatíveis](docs/guides/supported-printers.md) (em inglês) indica o que foi testado em um equipamento real e o que só foi executado no simulador.

## Baixar, compilar e executar

O Reyin é distribuído como código-fonte. Uma versão também pode trazer binários prontos: um aplicativo para macOS não assinado (veja abaixo), a biblioteca C para Linux (`.so` com o seu cabeçalho) e o editor para desktop Linux. Nesta versão alfa não há instaladores, binários assinados, binários para Windows nem arquivos de aplicativo para celular. Os crates Rust são publicados no crates.io a partir da alfa.2 (as notas da versão dizem se esta versão está lá); os pacotes para npm, PyPI e pub.dev ainda não foram publicados.

1. **Obtenha o código-fonte.** Clone o repositório. Quando uma versão for publicada, o arquivo de código-fonte dela também poderá ser baixado na [página de versões](https://github.com/Ayni-Commons/reyin/releases).

   ```sh
   git clone https://github.com/Ayni-Commons/reyin.git
   cd reyin
   ```

2. **Instale o Rust.** Use o [rustup](https://rustup.rs/); a versão do conjunto de ferramentas está fixada em `rust-toolchain.toml` e é selecionada automaticamente.

3. **Compile a ferramenta de linha de comando e imprima no simulador** (não é preciso ter impressora):

   ```sh
   cargo build --release --locked -p reyin-cli
   ./target/release/reyin --version
   ./target/release/reyin --sim discover
   ./target/release/reyin --sim print --wait --media 4x6 tests/fixtures/inputs/gradient_400x300.png
   ```

4. **Compile o editor de etiquetas** (versão para desktop):

   ```sh
   cargo run --release --locked -p reyin-editor-ui --features desktop
   ```

   No Linux, a compilação precisa dos pacotes de desenvolvimento da sua distribuição para WebKitGTK 4.1, GTK 3, libxdo, D-Bus, udev e OpenSSL. No Debian e no Ubuntu (a lista que as compilações das versões usam, no Debian 12):

   ```sh
   sudo apt install build-essential pkg-config clang cmake libwebkit2gtk-4.1-dev libgtk-3-dev libxdo-dev libdbus-1-dev libudev-dev libssl-dev
   ```

O guia [Getting started](docs/guides/getting-started.md) (em inglês) continua a partir daqui. No momento, não há integração contínua hospedada para este repositório; as verificações são locais, veja [CONTRIBUTING.md](CONTRIBUTING.md) (em inglês). A documentação técnica está em inglês.

## Editor para Linux pré-compilado

O editor para Linux anexado a uma versão é compilado para x86_64 e aarch64 e precisa da glibc 2.35 ou mais recente e de uma sessão gráfica de desktop. Ele também precisa de três bibliotecas de execução: WebKitGTK 4.1, GTK 3 e libxdo 3. Instalações de desktop costumam ter as duas primeiras; instalações mínimas e de servidor geralmente não têm nenhuma delas, e os pacotes do GTK e do WebKitGTK não instalam a libxdo. A biblioteca C para Linux precisa apenas da glibc 2.34 ou mais recente.

### Guia rápido para Linux

| Distribuição | Instale as bibliotecas de execução |
|---|---|
| Debian 12 e 13, Ubuntu 22.04 e 24.04 | `sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0 libxdo3` |
| Fedora 42 | `sudo dnf install webkit2gtk4.1 gtk3 libxdo` |
| Arch Linux, openSUSE Tumbleweed | Sem suporte no editor pré-compilado: elas trazem a libxdo 4, e o editor precisa da libxdo 3. [Compile a partir do código-fonte](#baixar-compilar-e-executar). |
| Debian 11, Ubuntu 20.04 e outros sistemas com glibc anterior à 2.35 | Antigos demais para o editor pré-compilado. [Compile a partir do código-fonte](#baixar-compilar-e-executar). |

Em cada sistema suportado listado, os pacotes foram instalados e o `ldd` encontrou todas as bibliotecas de que o editor e a biblioteca C precisam, em x86_64 e aarch64; o editor também foi iniciado no Debian 13. Outras distribuições e derivadas podem dar outros nomes aos pacotes.

```sh
# Veja a versão da glibc (a primeira linha deve dizer 2.35 ou mais recente)
ldd --version

# Confira os arquivos baixados, na pasta que os contém junto com o SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS

# Descompacte e inicie (troque <version> e <arch> pelos do arquivo)
tar -xzf reyin-editor-<version>-linux-<arch>.tar.gz
./reyin-editor-<version>-linux-<arch>/reyin-editor

# Liste as bibliotecas que ainda faltam (sem saída, não falta nenhuma)
ldd ./reyin-editor-<version>-linux-<arch>/reyin-editor | grep "not found"
```

| Se o editor parar com | Faça isto |
|---|---|
| `libxdo.so.3: cannot open shared object file` | Instale `libxdo3` (Debian, Ubuntu) ou `libxdo` (Fedora). |
| `libwebkit2gtk-4.1.so.0` ou `libgtk-3.so.0: cannot open shared object file` | Instale os pacotes do WebKitGTK 4.1 e do GTK 3 indicados no guia rápido. |
| `` version `GLIBC_2.35' not found `` | O sistema é antigo demais para o editor pré-compilado; compile a partir do código-fonte. |
| `Failed to initialize GTK` | Não há sessão gráfica. Inicie o editor a partir de uma sessão de desktop. Para testá-lo numa máquina sem tela, instale o `xvfb` (Debian, Ubuntu) ou o `xorg-x11-server-Xvfb` (Fedora) e execute `xvfb-run -a ./reyin-editor-<version>-linux-<arch>/reyin-editor`. |

## Versão para macOS não assinada

O aplicativo para macOS anexado a uma versão tem apenas assinatura ad hoc e **não é notarizado** pela Apple; por isso é identificado como não assinado. O Gatekeeper bloqueia a primeira abertura.

1. Antes de abrir, confira o download com as somas SHA-256 publicadas com a versão: `shasum -a 256 <arquivo>`.
2. Descompacte o download e mova `Reyin.app` para `/Applications` e tente abri-lo uma vez.
3. Abra **Ajustes do Sistema > Privacidade e Segurança** e escolha **Abrir Mesmo Assim** ao lado da mensagem sobre o Reyin. O texto exato e o lugar variam conforme a versão do macOS.

Isto ignora a verificação do Gatekeeper; faça isso só depois de a soma de verificação conferir. Como alternativa, remova o atributo de quarentena no Terminal: `xattr -dr com.apple.quarantine /Applications/Reyin.app`.

## Por onde continuar

| Você quer | Leia |
| --- | --- |
| Usar a CLI, a biblioteca Rust, os bindings ou o daemon | [Guias](docs/guides/README.md) e a [folha de referência](docs/guides/reyin-cheatsheet.svg) |
| Entender o sistema | [Índice da documentação](docs/README.md) e a [visão geral da arquitetura](docs/architecture/overview.md) |
| Entender um protocolo ou formato de arquivo | [docs/standards/](docs/standards/README.md) |
| Encontrar ou relatar um modelo de impressora | [Índice de impressoras](docs/guides/printer-index.md) |
| Contribuir | [CONTRIBUTING.md](CONTRIBUTING.md) |
| Relatar um problema de segurança | [SECURITY.md](SECURITY.md) |

## Quem faz o Reyin

O Reyin é criado e mantido por **Fernando Sanjar Mazzilli** e publicado sob a organização [Ayni Commons](https://github.com/Ayni-Commons) no GitHub. Para dizer olá, tirar uma dúvida ou pedir permissão: contato@mazzilli.io.

## Licença

O código do Reyin é livre para usar, modificar e compartilhar, à sua escolha, sob a [Licença Apache 2.0](LICENSE-APACHE) ou a [Licença MIT](LICENSE-MIT). Copyright 2026 Fernando Sanjar Mazzilli. Os perfis de impressora e os modelos incluídos estão em domínio público (CC0-1.0). Fontes, ícones e dependências modificadas incluídos mantêm suas próprias licenças: veja [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) e [LICENSING.pt-BR.md](LICENSING.pt-BR.md).

Traduções não oficiais, para informação: os textos das licenças estão em [docs/licensing/](docs/licensing/README.md).

## O nome e o logotipo Reyin

Você pode dizer que seu projeto funciona com o Reyin, escrever sobre ele e compartilhar cópias sem alterações com o nome Reyin. O nome Reyin™, o logotipo e o ícone do aplicativo pertencem a Fernando Sanjar Mazzilli e não estão cobertos pelas licenças do código, para que todos possam sempre distinguir o Reyin oficial de outras versões. Se você publicar sua própria versão modificada, dê a ela um nome e um ícone próprios. Na dúvida se o seu uso está certo? É só perguntar em contato@mazzilli.io. Detalhes: [TRADEMARKS.pt-BR.md](TRADEMARKS.pt-BR.md).
