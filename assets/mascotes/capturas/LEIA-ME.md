# Nodal: evidências de perspectiva e custo

`nodal-3d-1.png` até `nodal-3d-4.png` são instantes separados por cerca de 1,1 s, com a geometria no ritmo de `thinking` para tornar a passagem em profundidade fácil de comparar (o texto de status continua em pronto, porque só o mascote foi alterado). `nodal-3d-escuta.png` mostra o estado `listening` real: os planos e a íris abertos, com nível de voz simulado. Capturas em 680 × 420 CSS px e DPR 2, usando o mesmo bundle do aplicativo, com transporte Tauri simulado.

O núcleo é um prisma hexagonal com um diafragma de seis lâminas. Cada lâmina vai de um canto até a tangente da abertura, então mudar o raio da íris gira as lâminas. As três esferas têm projeção com câmera a 450 unidades. Anéis são círculos no espaço, com precessão em três eixos. Segmentos, faces e esferas compartilham uma lista ordenada por Z: partes distantes são desenhadas antes das faces opacas do módulo; partes próximas, depois. Os detalhes da face frontal têm profundidade explícita, para manter a ordem quando o módulo inclina. A ordenação é de pintor, não um z-buffer por pixel.

## Medição

Comparação com a versão anterior (núcleo octogonal e cubos), alternando as duas no mesmo navegador:

- Edge headless 159.0.4402.72, perfil isolado, Windows, DPR 2. Duas instâncias visíveis (52 px e 116 px), ambas em `ready`, janelas de 7 s, duas por versão.
- CPU dos processos `renderer`, via CDP `SystemInfo.getProcessInfo`, em porcentagem de **um núcleo**: **3,19% e 3,37%** na versão atual; 3,31% e 3,32% na anterior. Não inclui o processo GPU.
- Desenho das duas instâncias: **0,84 a 0,86 ms por quadro** na versão atual; 0,81 a 0,84 ms na anterior. A diferença está dentro da variação entre janelas.
- A máquina estava sob carga alta de outros programas. Os valores absolutos servem para comparar as duas versões entre si, não com medições feitas em outro momento.
- Agendamento de repouso em torno de 16 fps; estados ativos até 30 fps. Um timer dorme entre apresentações e solicita rAF somente para apresentar um quadro.
- `data-motion=paused`: nenhum quadro novo durante 5 s; nenhum timer/rAF pendente.
- Emulação de `prefers-reduced-motion: reduce` via CDP: pose estática, nenhum quadro novo em 3 s, nenhum agendamento pendente.
- Transição `ready` → `thinking`: a fase avançou cerca de 0,079 rad em 150 ms, enquanto a velocidade passou de 0,22 a 0,68 rad/s, a caminho de 1,65 rad/s.

Resultados brutos e profundidades por captura: `medicao.json`. É uma medição local, não uma garantia para todo hardware. A demonstração `../nodal-estados.html` contém uma cópia do renderizador da integração e funciona sem rede.
