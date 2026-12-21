# Nodal: evidências de perspectiva e custo

`nodal-3d-1.png` até `nodal-3d-4.png` são instantes separados por cerca de 1,1 s, com a geometria em movimento acelerado para tornar a passagem em profundidade fácil de comparar. `nodal-3d-escuta.png` mostra os planos se abrindo. Capturas em 680 × 420 CSS px e DPR 2, usando o mesmo bundle do aplicativo, com transporte Tauri simulado. As poses foram controladas para a captura; o texto de status pode continuar em pronto.

Cada cubo tem seis faces opacas, orientação própria e projeção com câmera a 450 unidades. Anéis são círculos no espaço, com precessão em três eixos. Segmentos e faces compartilham uma lista ordenada por Z: partes distantes são desenhadas antes das faces opacas do módulo; partes próximas, depois. Não há duplicação de satélites nem troca binária de camada. A projeção aumenta os objetos próximos; a iluminação das faces usa a normal no espaço da cena. As faces são pequenas e convexas; a ordenação é de pintor, não um z-buffer por pixel.

## Medição final

- Edge headless 159.0.4402.72, perfil isolado, Windows, DPR 2.
- Duas instâncias visíveis: 52 px e 116 px, ambas em `ready`.
- Janela de aproximadamente 20 segundos, após aquecimento.
- CPU acumulada dos processos `renderer`, via CDP `SystemInfo.getProcessInfo`: **0,377496 s / 20,0165 s = 1,89% de um núcleo**. Não é porcentagem dividida pela quantidade de núcleos da máquina; não inclui o processo GPU.
- Tempo instrumentado de desenho das duas instâncias: **147,8 ms** nesse intervalo; 320 quadros por instância. O restante inclui composição e trabalho do navegador.
- Agendamento de repouso em torno de 15 fps; estados ativos até 30 fps. Um timer dorme entre apresentações e solicita rAF somente para apresentar um quadro.
- `data-motion=paused`: nenhum quadro novo durante 5 s; nenhum timer/rAF pendente. O processo do navegador acumulou 4,8 ms de trabalho de fundo nesse período, não atribuídos ao mascote.
- Emulação real de `prefers-reduced-motion: reduce` via CDP: pose estática, nenhum quadro novo, nenhum agendamento pendente.
- Transição `ready` → `thinking`: fase avançou continuamente cerca de 0,082 rad em 150 ms, enquanto velocidade passou de 0,22 a 0,685 rad/s, a caminho de 1,65 rad/s.

Resultados brutos e profundidades por captura: `medicao.json`. Os números são uma medição local de uma amostra, não uma garantia para todo hardware. Build verificado com `npm run build`. A demonstração `../nodal-estados.html` contém uma cópia exata do renderizador da integração e funciona sem rede.
