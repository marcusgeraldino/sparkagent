# Avisos de terceiros

O Spark é distribuído sob **GPL-3.0-or-later** (ver `LICENSE`). Esta licença vale para o
executável porque ele embute o **espeak-ng** (GPL-3.0-or-later), que entra pelo piper-phonemize estático (o sherpa-onnx 2
deixou de embuti-lo).

Este arquivo lista os componentes de terceiros embutidos no executável, com versão, licença e
origem do código. As licenças dos **modelos de voz** baixados em tempo de execução estão em
[`docs/LICENSES-MODELS.md`](docs/LICENSES-MODELS.md).

Onde algo não pôde ser confirmado na fonte, está marcado como **a confirmar**.

## Componentes embutidos no executável

| Componente | Versão fixada | Licença | Código-fonte |
|---|---|---|---|
| sherpa-onnx | v2.0.4 | Apache-2.0 | https://github.com/k2-fsa/sherpa-onnx/tree/v2.0.4 |
| ONNX Runtime | 1.28.2 (binários de `csukuangfj/onnxruntime-libs`) | MIT | https://github.com/microsoft/onnxruntime · binários: https://github.com/csukuangfj/onnxruntime-libs/releases/tag/v1.28.2 |
| espeak-ng (fork `csukuangfj/espeak-ng`) | commit `ed530aa113046142eb5115cf2fc9157854d0ffe1` | GPL-3.0-or-later | https://github.com/csukuangfj/espeak-ng/tree/ed530aa113046142eb5115cf2fc9157854d0ffe1 · upstream: https://github.com/espeak-ng/espeak-ng |
| piper-phonemize (fork `csukuangfj/piper-phonemize`), crate `piper-phonemize-sys` | v1.6.1 | crate: GPL-3.0-or-later; código original MIT (Michael Hansen) | https://github.com/csukuangfj/piper-phonemize/tree/v1.6.1 · upstream: https://github.com/rhasspy/piper-phonemize |
| kaldi-native-fbank | v1.23.3 | Apache-2.0 | https://github.com/csukuangfj/kaldi-native-fbank/tree/v1.23.3 |
| kaldi-decoder | v0.6.5 | Apache-2.0 | https://github.com/k2-fsa/kaldi-decoder/tree/v0.6.5 |
| kaldifst | v1.9.2 | Apache-2.0 | https://github.com/k2-fsa/kaldifst/tree/v1.9.2 |
| openfst (fork `csukuangfj/openfst`) | `v1.8.5-2026-11-21` | Apache-2.0 | https://github.com/csukuangfj/openfst/tree/v1.8.5-2026-11-21 |
| kaldi_native_io | v1.23.2 | Apache-2.0 | https://github.com/csukuangfj/kaldi_native_io/tree/v1.23.2 |
| kissfft | commit `febd4caeed32e33ad8b2e0bb5ea77542c40f18ec` | BSD-3-Clause | https://github.com/mborgerding/kissfft/tree/febd4caeed32e33ad8b2e0bb5ea77542c40f18ec |
| utf8proc | v2.12.0 | licença própria no estilo MIT, mais os termos dos dados Unicode (`LICENSE.md`) | https://github.com/JuliaStrings/utf8proc/tree/v2.12.0 |
| simple-sentencepiece | v0.7 | Apache-2.0 | https://github.com/pkufool/simple-sentencepiece/tree/v0.7 |
| hclust-cpp (fastcluster, © Daniel Müllner) | tag `2026-02-25` | BSD (cláusulas de redistribuição, conforme o `LICENSE` do repositório; nome exato da variante **a confirmar**) | https://github.com/csukuangfj/hclust-cpp/tree/2026-02-25 |

### Como cada licença foi conferida

- **sherpa-onnx v2.0.4:** `LICENSE` no tag `v2.0.4` (Apache License 2.0).
- **ONNX Runtime 1.28.2:** versão e URL dos binários em `cmake/onnxruntime-win-x64-static.cmake` do
  tag `v2.0.4` do sherpa-onnx. Licença: `LICENSE` da
  branch `main` de `microsoft/onnxruntime` (MIT). **Não conferi o `LICENSE` no próprio tag 1.28.2.**
- **espeak-ng:** commit e hash em `cmake/espeak-ng.cmake` do tag `v1.6.1` do piper-phonemize. O `README.md`
  do fork diz "released under the GPL version 3 or later"; o cabeçalho de `src/libespeak-ng/speech.c`
  diz "either version 3 of the License, or (at your option) any later version".
- **piper-phonemize v1.6.1:** o crate declara GPL-3.0-or-later no crates.io, e o GitHub identifica o fork como GPL-3.0.
- **Demais bibliotecas:** versões em `cmake/*.cmake` do tag `v2.0.4` do sherpa-onnx; licença conferida no arquivo
  `LICENSE`/`COPYING` da branch principal de cada repositório, **não no tag exato**.
- **hclust-cpp:** versão em `cmake/hclust-cpp.cmake`; o `LICENSE` do repositório reproduz o texto BSD
  de `fastcluster`. Qual variante BSD se aplica exatamente **a confirmar**.

Outras bibliotecas que o CMake do sherpa-onnx baixa (por exemplo `portaudio`, `websocketpp`, `asio`,
`json`, `googletest`, `pybind11`) só entram nos alvos de exemplo, servidor e testes. **A confirmar**
se alguma delas acaba no executável do Spark. O que for ligado de fato deve ser conferido pelo
build, não por esta lista.

## Dependências Rust

Crates Rust (reqwest, rustls, ring, tokio, tar, bzip2, sha2, thiserror, tauri e outras) são
licenciadas pelos seus autores. A lista completa e as versões exatas estão no `Cargo.lock`. Para o
texto de licença de cada crate, gere o aviso com `cargo about` (ou ferramenta equivalente) a partir
do `Cargo.lock`.

## Atualização

Ao trocar a versão do sherpa-onnx, do ONNX Runtime ou de qualquer componente acima, atualize esta
tabela no mesmo commit, junto com o pin no build.
