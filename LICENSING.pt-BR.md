# Licenciamento do Reyin

> **Tradução não oficial, apenas para informação.** Em caso de divergência, prevalece o texto em inglês de [LICENSING.md](LICENSING.md).
>
> *Unofficial translation for information only. The English text in LICENSING.md prevails.*

Outros idiomas: [English](LICENSING.md) · [Italiano](LICENSING.it.md)

## Código-fonte

Salvo indicação em contrário em um arquivo ou componente, o código-fonte próprio do Reyin (a biblioteca, os drivers, os bindings, a ferramenta de linha de comando, o daemon e o editor) é disponibilizado sob qualquer uma das licenças abaixo, à sua escolha:

- [Licença MIT](LICENSE-MIT)
- [Apache License, versão 2.0](LICENSE-APACHE)

A expressão SPDX é `MIT OR Apache-2.0`. Você pode usar o código sob a licença que escolher, em software de código aberto ou proprietário, nos termos dessa licença. Mantenha os avisos que ela exige. Copyright 2026 Fernando Sanjar Mazzilli.

## Perfis de impressora e modelos

Os dados próprios de perfis de impressora e os modelos de etiqueta incluídos, conforme designados em `REUSE.toml`, são disponibilizados sob a CC0 1.0 Universal ([LICENSES/CC0-1.0.txt](LICENSES/CC0-1.0.txt)). O código que gera ou processa esses dados segue as licenças do código.

## Material de terceiros

O material de terceiros mantém os seus próprios termos.

- **Dependências Rust**, incluindo as cópias com correções em `vendor/`: listadas, com os textos das licenças, em [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES).
- **Fontes** em `crates/reyin-render/fonts/`: SIL Open Font License 1.1 ([LICENSES/OFL-1.1.txt](LICENSES/OFL-1.1.txt)); o arquivo de licença de cada fonte está ao lado dela.
- **Ícones imprimíveis para etiquetas** em `crates/reyin-editor-ui/assets/label-icons/`: dos conjuntos de ícones Lucide, Tabler e Bootstrap, sob as licenças ISC e MIT; os detalhes estão em `crates/reyin-editor-ui/public/label-icon-licenses.txt`.

O arquivo `REUSE.toml` registra a licença e o titular dos direitos autorais de cada arquivo.

## Nome e arte da marca

As licenças do código não concedem direitos de marca e não licenciam o nome, o logotipo nem o ícone do aplicativo Reyin. Os termos aplicáveis estão em [LICENSES/LicenseRef-Reyin-Brand.txt](LICENSES/LicenseRef-Reyin-Brand.txt), e [TRADEMARKS.pt-BR.md](TRADEMARKS.pt-BR.md) os explica com exemplos.

## Contribuições

As contribuições são aceitas nos mesmos termos do código, com a assinatura do Developer Certificate of Origin. Veja [CONTRIBUTING.md](CONTRIBUTING.md).

## Traduções

Traduções não oficiais dos textos das licenças MIT e Apache-2.0 para o português (Brasil) e o italiano estão em [docs/licensing/](docs/licensing/README.md). Elas servem apenas para informação e não são juridicamente vinculantes. Nenhuma das duas licenças tem tradução oficial. Prevalecem os textos em inglês de `LICENSE-MIT` e `LICENSE-APACHE`.

## Histórico

O histórico público deste repositório começa com a primeira versão alfa do código-fonte. Este arquivo descreve os termos da revisão da qual faz parte.
