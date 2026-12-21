# Licenças dos modelos de voz

Modelos baixados em tempo de execução pelo crate `spark-models` (catálogo em
`crates/spark-models/src/catalog.rs`). Os componentes embutidos no executável estão em
[`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md).

Cada modelo traz a URL exata que o catálogo baixa e o sha256 do arquivo compactado, verificado antes
da extração (`None` significaria "sem verificação"; hoje nenhum está assim).

Onde a licença não pôde ser confirmada na fonte, está marcado como **a confirmar**.

## Resumo

| id | Modelo | Licença do modelo | Atribuição exigida |
|---|---|---|---|
| `kws-en` | Zipformer KWS, GigaSpeech 3.3M (sherpa-onnx) | Apache-2.0 | Sim, pela licença Apache-2.0 (aviso de copyright e NOTICE, se houver) |
| `vad` | Silero VAD | MIT | Sim, manter o aviso de copyright da licença MIT |
| `asr-pt` | NVIDIA parakeet-tdt-0.6b-v3 (int8, sherpa-onnx) | CC-BY-4.0 | **Sim**, com menção à NVIDIA e indicação de modificações |
| `tts-pt` | Piper `pt_BR-faber-medium` (VITS, sherpa-onnx) | **a confirmar** (ver seção) | **a confirmar** |

## kws-en: Zipformer KWS, GigaSpeech 3.3M

- **Licença:** Apache-2.0. Conferido no front matter do `README.md` instalado em
  `%APPDATA%\com.spark.assistant\models\kws-en\README.md` (`license: Apache License 2.0`).
- **Autor / origem:** modelo treinado com icefall e convertido para ONNX para o sherpa-onnx (k2-fsa).
  O README instalado aponta o repositório ModelScope `pkufool/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01`.
- **URL de origem (releases do sherpa-onnx):** https://github.com/k2-fsa/sherpa-onnx/releases
- **URL exata baixada:** https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2
- **sha256 do catálogo (arquivo compactado):** `f170013b4716e41b62b9bfd809687c207cef798ef9bc6534d524e17af9b6561a`
- **A confirmar:** termos próprios do dataset de treino GigaSpeech. A licença do modelo acima não depende deles, mas a confirmação fica pendente.

## vad: Silero VAD

- **Licença:** MIT. Conferido em `LICENSE` do repositório https://github.com/snakers4/silero-vad (branch `master`), "Copyright (c) 2020-present Silero Team".
- **Autor:** Silero Team.
- **URL de origem do código:** https://github.com/snakers4/silero-vad
- **URL exata baixada:** https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx
- **sha256 do catálogo (arquivo direto, sem compactação):** `9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6`
- **A confirmar:** que o arquivo publicado no release do sherpa-onnx é idêntico ao do repositório silero-vad. A licença MIT é a do repositório.

## asr-pt: NVIDIA parakeet-tdt-0.6b-v3 (int8)

- **Licença:** CC-BY-4.0. Conferido no front matter (`license: cc-by-4.0`) e na seção "License/Terms of Use" do card de https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3 ("Use of this model is governed by the CC-BY-4.0 license").
- **Autor original:** NVIDIA (pesos). O `README.md` instalado em `%APPDATA%\com.spark.assistant\models\asr-pt\README.md` diz que "NVIDIA trained the weights".
- **Conversão:** o `README.md` instalado diz que "the sherpa-onnx project exported them from the original `.nemo` checkpoint" e que o pacote int8 traz "quantised graphs". Conversão para ONNX e quantização int8 foram feitas pelo projeto sherpa-onnx, não pela NVIDIA.
- **URL de origem do modelo:** https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3
- **URL de origem do pacote ONNX:** https://github.com/k2-fsa/sherpa-onnx/releases
- **URL exata baixada:** https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2
- **sha256 do catálogo (arquivo compactado):** `a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1`
- **Atribuição exigida pela CC-BY-4.0:** indicar o crédito à NVIDIA como autora do modelo, o link para a licença CC-BY-4.0 e que o modelo foi **convertido para ONNX e quantizado para int8 pelo projeto sherpa-onnx**. Sugestão de texto para a tela "Sobre": "Reconhecimento de voz: NVIDIA parakeet-tdt-0.6b-v3 (CC-BY-4.0), convertido para ONNX e quantizado em int8 pelo projeto sherpa-onnx."
- **A confirmar:** termos dos datasets de treino listados no card (`nvidia/Granary`, `nemo/asr-set-3.0`). O card atribui a licença do modelo ao CC-BY-4.0, mas não consegui confirmar nos datasets upstream se há restrições adicionais.

## tts-pt: Piper pt_BR-faber-medium (VITS, sherpa-onnx)

- **Licença do modelo:** **a confirmar.** Nenhum dos cards consultados declara a licença do modelo em si.
- **Licença do dataset (declarada no card):** CC0, dataset https://github.com/OHF-Voice/voice-datasets.
- **Repositório de vozes Piper:** https://huggingface.co/rhasspy/piper-voices (front matter: `license: mit`). Essa licença é do repositório de vozes, **não** prova a licença de cada voz. Não assumi que MIT ou CC0 cubram o modelo inteiro.
- **Divergência entre os cards:** o `MODEL_CARD` instalado em `%APPDATA%\com.spark.assistant\models\tts-pt\MODEL_CARD` diz "Finetuned from U.S. English lessac voice (medium quality)". O card upstream em https://huggingface.co/rhasspy/piper-voices/blob/main/pt/pt_BR/faber/medium/MODEL_CARD diz "Finetuned from the U.S. English hifi_tts_92 base model … with MRD and SDP". Os dois são de versões diferentes do mesmo modelo ou um dos cards está desatualizado. **A confirmar** qual base foi usada no pacote do sherpa-onnx.
- **Termos da base de treino:** a licença da voz-base (lessac ou hifi_tts_92) **a confirmar**. Não confirmei os termos dessas bases.
- **Autor:** **a confirmar** (nenhum dos cards consultados nomeia o autor da voz).
- **URL de origem do modelo:** https://huggingface.co/rhasspy/piper-voices/tree/main/pt/pt_BR/faber/medium
- **URL de origem do pacote sherpa-onnx:** https://github.com/k2-fsa/sherpa-onnx/releases
- **URL exata baixada:** https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-pt_BR-faber-medium.tar.bz2
- **sha256 do catálogo (arquivo compactado):** `7add3f923ad6bc25ca8a192805fd1a64d1b3893e4611c4a9719545a825039a83`
- **Ação recomendada antes de distribuir:** confirmar com o upstream (rhasspy/piper-voices ou OHF-Voice) a licença de `pt_BR-faber-medium.onnx`, e registrar a resposta aqui. Enquanto isso, o aviso no app deve dizer que a licença é **a confirmar**.

## Como atualizar

Ao trocar um modelo do catálogo, atualize a linha do resumo, a seção do modelo, a URL e o sha256,
e confira de novo a licença na fonte.
