//! Confirmação de ações sensíveis do `spark-mcp` (Fase 2). Contrato: `docs/ARCHITECTURE.md`.
//!
//! O `spark-mcp` pede permissão por um pipe nomeado local antes de abrir URLs/apps/pastas ou mexer no
//! volume. O núcleo decide (função pura [`needs_ask`]) se aprova na hora ou pergunta ao usuário
//! (overlay: teclado/clique; voz: pergunta falada + resposta falada). Tudo é fail-closed.
//!
//! Camadas, para poder testar sem Tauri:
//! - [`State`]: máquina de estados PURA (turno vigente, contaminação por worker, pedido pendente);
//! - [`Hub`]: guarda o `State` num mutex, emite eventos e resolve pedidos através de [`Ui`];
//! - servidor do pipe ([`serve`]): lê um pedido por conexão e chama [`Hub::handle`];
//! - [`TauriUi`]: liga o `Hub` a eventos do Tauri, ao overlay e à voz.
//!
//! Ordem de locks: motor → `Hub` → voz (`voice_begin` roda sob o `Hub`; `voice_ended` depois dele).

use crate::vision::Quadro;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State as TauriState};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

/// Prazo para o usuário decidir.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(30);
/// Tamanho máximo da linha de pedido.
pub const MAX_LINE: usize = 4096;
/// Prazo para o cliente enviar o pedido.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Tamanho máximo (em caracteres) de título e detalhe.
pub const MAX_TEXT: usize = 300;
/// Quanto o pedido espera o `tool_use` correspondente aparecer no stdout.
pub const BARRIER_TIMEOUT: Duration = Duration::from_secs(3);
/// Créditos de barreira guardados por worker (limite defensivo).
const MAX_CREDITS: usize = 32;
const BARRIER_POLL: Duration = Duration::from_millis(10);
/// Máximo de conexões tratadas ao mesmo tempo.
const MAX_CONNS: usize = 16;

// ───────────────────────── tipos do protocolo ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Acao {
    AbrirUrl,
    AbrirApp,
    AbrirPasta,
    AbrirConfiguracoes,
    DefinirVolume,
    VerTela,
    Lembrar,
    Esquecer,
    BuscarConversas,
}

impl Acao {
    fn is_memory(self) -> bool {
        matches!(self, Acao::Lembrar | Acao::Esquecer)
    }
}

/// `config.json`: `"confirmar_acoes": "auto" | "sempre"`. Valor desconhecido = `sempre` (mais seguro).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfirmMode {
    #[default]
    Auto,
    #[serde(other)]
    Sempre,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Request {
    pub token: String,
    pub acao: Acao,
    pub alvo: String,
    pub descricao: String,
    /// Argumentos crus da chamada MCP (`{"alvo":..}` / `{"nivel":..,"mudo":..}`): casam com o `tool_use`.
    #[serde(default)]
    pub entrada: serde_json::Value,
}

/// Motivos de recusa devolvidos ao `spark-mcp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motivo {
    Usuario,
    Tempo,
    Cancelado,
    SemTurno,
    Invalido,
}

impl Motivo {
    fn as_str(self) -> &'static str {
        match self {
            Motivo::Usuario => "usuario",
            Motivo::Tempo => "tempo",
            Motivo::Cancelado => "cancelado",
            Motivo::SemTurno => "sem_turno",
            Motivo::Invalido => "invalido",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Response {
    pub aprovado: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motivo: Option<&'static str>,
    /// Só no `ver_tela` aprovado.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub imagens: Vec<Quadro>,
    /// Só na memória e no histórico: o resultado, para o modelo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub texto: Option<String>,
    /// Falha ao executar no núcleo (mensagem para o modelo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub erro: Option<String>,
}

impl Response {
    fn approved() -> Self {
        Self {
            aprovado: true,
            motivo: None,
            imagens: Vec::new(),
            texto: None,
            erro: None,
        }
    }

    fn denied(m: Motivo) -> Self {
        Self {
            aprovado: false,
            motivo: Some(m.as_str()),
            imagens: Vec::new(),
            texto: None,
            erro: None,
        }
    }

    fn failed(erro: String) -> Self {
        Self {
            erro: Some(erro),
            ..Self::denied(Motivo::Invalido)
        }
    }

    fn to_line(&self) -> String {
        let mut s = serde_json::to_string(self).unwrap_or_else(|_| r#"{"aprovado":false}"#.into());
        s.push('\n');
        s
    }
}

/// Quem resolveu a confirmação (vai no `spark://confirm-end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Usuario,
    Voz,
    Tempo,
    Cancelado,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Usuario => "usuario",
            Via::Voz => "voz",
            Via::Tempo => "tempo",
            Via::Cancelado => "cancelado",
        }
    }

    fn motivo(self) -> Motivo {
        match self {
            Via::Usuario | Via::Voz => Motivo::Usuario,
            Via::Tempo => Motivo::Tempo,
            Via::Cancelado => Motivo::Cancelado,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub aprovado: bool,
    pub via: Via,
}

impl Decision {
    fn response(self) -> Response {
        if self.aprovado {
            Response::approved()
        } else {
            Response::denied(self.via.motivo())
        }
    }
}

/// Interpreta a linha do pedido. Qualquer problema (tamanho, JSON, ação desconhecida, token vazio) é `Err`.
pub fn parse_request(line: &[u8]) -> Result<Request, Motivo> {
    if line.len() > MAX_LINE {
        return Err(Motivo::Invalido);
    }
    let r: Request = serde_json::from_slice(line).map_err(|_| Motivo::Invalido)?;
    if r.token.is_empty() {
        return Err(Motivo::Invalido);
    }
    Ok(r)
}

/// Remove controles, formatação bidi/invisível e limita o tamanho (defesa em profundidade: o cliente já faz).
pub fn sanitize(texto: &str) -> String {
    let limpo: String = texto
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c,
                    '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{061C}'
                    | '\u{FEFF}')
        })
        .collect();
    let limpo = limpo.trim();
    if limpo.chars().count() <= MAX_TEXT {
        limpo.to_owned()
    } else {
        let mut s: String = limpo.chars().take(MAX_TEXT - 1).collect();
        s.push('…');
        s
    }
}

// ───────────────────────── política ─────────────────────────

/// Pergunta ao usuário ou aprova direto? `contaminado`: o worker (processo claude e seu contexto) já
/// leu a web (WebSearch/WebFetch) desde o último reset/promoção. Contaminado = TODA ação pergunta.
pub fn needs_ask(mode: ConfirmMode, contaminado: bool) -> bool {
    mode == ConfirmMode::Sempre || contaminado
}

/// Ferramenta MCP por trás de cada ação: o `tool_use` dela sai no stdout ANTES de o claude chamar o
/// servidor MCP, e é a barreira de ordenação entre stdout e pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    Open,
    Volume,
    Screen,
    Remember,
    Forget,
    History,
}

const TOOL_OPEN: &str = "mcp__spark__abrir_app";
const TOOL_VOLUME: &str = "mcp__spark__definir_volume";
const TOOL_SCREEN: &str = "mcp__spark__ver_tela";
const TOOL_REMEMBER: &str = "mcp__spark__lembrar";
const TOOL_FORGET: &str = "mcp__spark__esquecer";
const TOOL_HISTORY: &str = "mcp__spark__buscar_conversas";

impl Gate {
    fn of(a: Acao) -> Self {
        match a {
            Acao::DefinirVolume => Gate::Volume,
            Acao::VerTela => Gate::Screen,
            Acao::Lembrar => Gate::Remember,
            Acao::Esquecer => Gate::Forget,
            Acao::BuscarConversas => Gate::History,
            _ => Gate::Open,
        }
    }

    fn from_tool(name: &str) -> Option<Self> {
        match name {
            TOOL_OPEN => Some(Gate::Open),
            TOOL_VOLUME => Some(Gate::Volume),
            TOOL_SCREEN => Some(Gate::Screen),
            TOOL_REMEMBER => Some(Gate::Remember),
            TOOL_FORGET => Some(Gate::Forget),
            TOOL_HISTORY => Some(Gate::History),
            _ => None,
        }
    }
}

// ───────────────────────── resposta falada ─────────────────────────

/// Únicas respostas (normalizadas) que aprovam. Qualquer outra coisa é negada.
const AFIRMATIVAS: &[&str] = &[
    "sim",
    "sim pode",
    "pode",
    "pode sim",
    "pode abrir",
    "pode mudar",
    "pode ver",
    "pode olhar",
    "pode guardar",
    "pode salvar",
    "pode lembrar",
    "pode esquecer",
    "pode apagar",
    "pode procurar",
    "pode buscar",
    "confirma",
    "confirmo",
    "confirmado",
    "claro",
    "claro que sim",
    "ok",
    "isso",
    "sim por favor",
    "pode ir",
    "manda",
];

fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        o => o,
    }
}

/// Minúsculas, sem acento, sem pontuação, espaços colapsados.
pub fn normalize_speech(text: &str) -> String {
    let lower: String = text
        .chars()
        .flat_map(char::to_lowercase)
        .map(fold)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    lower.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A transcrição inteira é uma das respostas afirmativas da lista fechada?
pub fn is_yes(text: &str) -> bool {
    AFIRMATIVAS.contains(&normalize_speech(text).as_str())
}

/// A transcrição contém a palavra de ativação ("spark", "espark"…)?
pub fn mentions_wake_word(text: &str) -> bool {
    normalize_speech(text)
        .split(' ')
        .any(|w| w.contains("spark"))
}

// ───────────────────────── estado puro ─────────────────────────

struct TurnCtx {
    turn_id: u64,
    token: String,
    /// Tempo já gasto esperando confirmações (estende o prazo do turno).
    paused: Duration,
}

/// Estado por WORKER (indexado pelo token), independente de turno.
#[derive(Default)]
struct WorkerFlags {
    /// Leu a web desde que nasceu (até reset/promoção, que descartam o worker).
    web: bool,
    /// Viu a tela (`ver_tela`): o que estava nela também é conteúdo não confiável.
    tela: bool,
    /// Recebeu trechos de uma conversa antiga que tinha lido conteúdo externo.
    historico: bool,
    /// PID do processo `claude` do worker (raiz da árvore a que o `spark-mcp` deve pertencer).
    pid: Option<u32>,
    /// Créditos (barreira): `tool_use` completos de ferramentas de ação vistos no stdout NO TURNO
    /// ATUAL, ainda não consumidos. Cada pedido consome exatamente um, de mesma ferramenta e entrada.
    credits: Vec<(Gate, serde_json::Value)>,
}

/// Normaliza a entrada para comparação: `null`s do nível de cima somem (campo ausente = `None`).
/// (Os objetos do `serde_json` são ordenados por chave, então a ordem original não importa.)
pub fn normalize_input(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => serde_json::Value::Object(
            m.iter()
                .filter(|(_, x)| !x.is_null())
                .map(|(k, x)| (k.clone(), x.clone()))
                .collect(),
        ),
        o => o.clone(),
    }
}

struct Pending {
    id: u64,
    turn_id: u64,
    started: Instant,
    tx: oneshot::Sender<Decision>,
    /// Payload do `spark://confirm`, para reenviar a uma interface que carregou depois.
    card: serde_json::Value,
}

/// O que fazer com um pedido que chegou.
#[derive(Debug, PartialEq, Eq)]
pub enum Admit {
    Deny(Motivo),
    Approve,
    /// Perguntar ao usuário (turno do pedido).
    Ask(u64),
    /// Ainda sem a barreira (o `tool_use` pode não ter sido lido): tentar de novo.
    Wait,
}

/// Pedido resolvido (para emitir `confirm-end`).
#[derive(Debug, PartialEq, Eq)]
pub struct Resolved {
    pub id: u64,
    pub decision: Decision,
}

#[derive(Default)]
pub struct State {
    turn: Option<TurnCtx>,
    workers: HashMap<String, WorkerFlags>,
    /// Tokens de workers descartados: nunca mais recriam estado.
    retired: HashSet<String>,
    pending: Option<Pending>,
    next_id: u64,
}

fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

impl State {
    /// Início de um turno do worker ativo (`token` é o dele; `pid` o do processo `claude`).
    /// Os créditos de barreira de turnos anteriores são descartados.
    pub fn begin_turn(&mut self, turn_id: u64, token: &str, pid: Option<u32>) {
        if !self.retired.contains(token) {
            let w = self.workers.entry(token.to_owned()).or_default();
            w.pid = pid;
            w.credits.clear();
        }
        self.turn = Some(TurnCtx {
            turn_id,
            token: token.to_owned(),
            paused: Duration::ZERO,
        });
    }

    /// `content_block_start` de um `tool_use` lido do stdout: WebSearch/WebFetch contaminam o worker.
    /// Vale para todo evento lido, mesmo fora de turno; tokens aposentados são ignorados.
    pub fn observe_tool(&mut self, token: &str, name: &str) {
        if self.retired.contains(token) {
            return;
        }
        if matches!(name, "WebSearch" | "WebFetch") {
            self.workers.entry(token.to_owned()).or_default().web = true;
        }
        if name == TOOL_SCREEN {
            self.workers.entry(token.to_owned()).or_default().tela = true;
        }
    }

    /// `tool_use` completo (mensagem `assistant`) lido do stdout. Além de contaminar (web), as
    /// ferramentas de ação viram CRÉDITO da barreira, mas só durante o turno atual do worker.
    pub fn observe_call(
        &mut self,
        token: &str,
        name: &str,
        input: &serde_json::Value,
        credit: bool,
    ) {
        self.observe_tool(token, name);
        if !credit || self.retired.contains(token) {
            return;
        }
        let Some(g) = Gate::from_tool(name) else {
            return;
        };
        if self.turn_of(token).is_none() {
            return;
        }
        if let Some(w) = self.workers.get_mut(token) {
            if w.credits.len() >= MAX_CREDITS {
                w.credits.remove(0);
            }
            w.credits.push((g, normalize_input(input)));
        }
    }

    /// Worker descartado (reset/promoção/queda): some com a contaminação e os créditos; eventos
    /// tardios dele (o `drive` antigo ainda pode estar lendo) passam a ser ignorados.
    pub fn forget_worker(&mut self, token: &str) {
        self.workers.remove(token);
        self.retired.insert(token.to_owned());
    }

    /// O contexto do worker tem conteúdo não confiável que importa para `acao`? A web vale para tudo. A
    /// tela vale para as ações no PC, mas não para olhar a tela de novo (senão toda pergunta de sequência
    /// sobre ela pediria confirmação, sem expor nada de um tipo novo). O histórico segue a mesma regra.
    pub fn contaminated(&self, token: &str, acao: Acao) -> bool {
        self.workers.get(token).is_some_and(|w| {
            w.web
                || (w.tela && acao != Acao::VerTela)
                || (w.historico && acao != Acao::BuscarConversas)
        })
    }

    /// O contexto do worker tem algum conteúdo externo?
    pub fn saw_external(&self, token: &str) -> bool {
        self.workers
            .get(token)
            .is_none_or(|w| w.web || w.tela || w.historico)
    }

    /// Entrega ao worker trechos do histórico, se o turno dele ainda valer.
    pub fn deliver_history(&mut self, token: &str, external: bool) -> Result<(), Motivo> {
        self.worker_pid(token)?;
        if external && let Some(w) = self.workers.get_mut(token) {
            w.historico = true;
        }
        Ok(())
    }

    /// PID do `claude` do worker dono do turno atual, se `token` for o dele.
    pub fn worker_pid(&self, token: &str) -> Result<Option<u32>, Motivo> {
        if self.turn_of(token).is_none() {
            return Err(Motivo::SemTurno);
        }
        Ok(self.workers.get(token).and_then(|w| w.pid))
    }

    /// Fim normal do turno: nega o pendente (`cancelado`) e esquece o turno.
    pub fn end_turn(&mut self, turn_id: u64, now: Instant) -> Option<Resolved> {
        if self.turn.as_ref().is_some_and(|t| t.turn_id == turn_id) {
            self.cancel_turn(now)
        } else {
            None
        }
    }

    /// Cancelamento (reset/promoção/interrupção/erro/shutdown): nega o pendente, descarta os
    /// créditos e esquece o turno.
    pub fn cancel_turn(&mut self, now: Instant) -> Option<Resolved> {
        let r = self.take_pending(false, Via::Cancelado, now);
        if let Some(t) = self.turn.take()
            && let Some(w) = self.workers.get_mut(&t.token)
        {
            w.credits.clear();
        }
        r
    }

    fn turn_of(&self, token: &str) -> Option<&TurnCtx> {
        self.turn.as_ref().filter(|t| same_token(&t.token, token))
    }

    /// Decide TUDO numa única seção crítica: turno/token, pendente, contaminação e barreira.
    /// - sem turno do token → `Deny(SemTurno)`; já há pendente → `Deny(Cancelado)`;
    /// - contaminado ou modo `sempre` → `Ask`;
    /// - existe crédito (mesma ferramenta, mesma entrada) → CONSOME e `Approve`;
    /// - sem crédito: `Wait` (o `tool_use` pode ainda não ter sido lido) ou, se `last`, `Ask`
    ///   (nunca aprova sem a barreira).
    pub fn admit(
        &mut self,
        token: &str,
        acao: Acao,
        entrada: &serde_json::Value,
        mode: ConfirmMode,
        last: bool,
    ) -> Admit {
        let Some(turn_id) = self.turn_of(token).map(|t| t.turn_id) else {
            return Admit::Deny(Motivo::SemTurno);
        };
        if self.pending.is_some() {
            return Admit::Deny(Motivo::Cancelado);
        }
        if needs_ask(mode, self.contaminated(token, acao)) {
            return Admit::Ask(turn_id);
        }
        let gate = Gate::of(acao);
        let wanted = normalize_input(entrada);
        let hit = self.workers.get_mut(token).and_then(|w| {
            let i = w
                .credits
                .iter()
                .position(|(g, v)| *g == gate && *v == wanted)?;
            w.credits.remove(i);
            Some(())
        });
        match (hit, last) {
            (Some(()), _) => Admit::Approve,
            (None, false) => Admit::Wait,
            (None, true) => Admit::Ask(turn_id),
        }
    }

    /// Abre o pedido pendente. Só chamar depois de `admit` = `Ask`.
    pub fn open(&mut self, turn_id: u64, now: Instant) -> (u64, oneshot::Receiver<Decision>) {
        self.next_id += 1;
        let id = self.next_id;
        let (tx, rx) = oneshot::channel();
        self.pending = Some(Pending {
            id,
            turn_id,
            started: now,
            tx,
            card: serde_json::Value::Null,
        });
        (id, rx)
    }

    /// Guarda o `spark://confirm` do pendente `id`.
    pub fn set_card(&mut self, id: u64, card: serde_json::Value) {
        if let Some(p) = self.pending.as_mut().filter(|p| p.id == id) {
            p.card = card;
        }
    }

    /// O `spark://confirm` do pedido pendente, com `expira_ms` = o que RESTA do prazo `timeout`.
    /// `None`: nada pendente, ou prazo esgotado.
    pub fn card_to_resend(&self, now: Instant, timeout: Duration) -> Option<serde_json::Value> {
        let p = self.pending.as_ref()?;
        let left = timeout.saturating_sub(now.saturating_duration_since(p.started));
        if p.card.is_null() || left.is_zero() {
            return None;
        }
        let mut card = p.card.clone();
        card["expira_ms"] = json!(left.as_millis() as u64);
        Some(card)
    }

    /// Resolve o pendente `id` (id desconhecido/antigo = `None`).
    pub fn resolve(&mut self, id: u64, aprovado: bool, via: Via, now: Instant) -> Option<Resolved> {
        if self.pending.as_ref().is_some_and(|p| p.id == id) {
            self.take_pending(aprovado, via, now)
        } else {
            None
        }
    }

    /// Resolve o pendente, qualquer que seja.
    pub fn resolve_current(&mut self, via: Via, now: Instant) -> Option<Resolved> {
        self.take_pending(false, via, now)
    }

    fn take_pending(&mut self, aprovado: bool, via: Via, now: Instant) -> Option<Resolved> {
        let p = self.pending.take()?;
        if let Some(t) = self.turn.as_mut().filter(|t| t.turn_id == p.turn_id) {
            t.paused += now.saturating_duration_since(p.started);
        }
        let decision = Decision { aprovado, via };
        let _ = p.tx.send(decision);
        Some(Resolved { id: p.id, decision })
    }

    pub fn pending_id(&self) -> Option<u64> {
        self.pending.as_ref().map(|p| p.id)
    }

    /// Tempo que o turno passou (ou está passando) esperando confirmação.
    pub fn paused(&self, turn_id: u64, now: Instant) -> Duration {
        let base = self
            .turn
            .as_ref()
            .filter(|t| t.turn_id == turn_id)
            .map_or(Duration::ZERO, |t| t.paused);
        let ongoing = self
            .pending
            .as_ref()
            .filter(|p| p.turn_id == turn_id)
            .map_or(Duration::ZERO, |p| now.saturating_duration_since(p.started));
        base + ongoing
    }
}

// ───────────────────────── Hub ─────────────────────────

/// Efeitos colaterais do `Hub` (eventos, overlay, voz). No app é [`TauriUi`]; nos testes, um registro.
pub trait Ui: Send + Sync + 'static {
    fn emit(&self, event: &'static str, payload: serde_json::Value);
    /// Mostra a ilha para o pedido `id`; só vale se ele ainda estiver pendente quando for aplicado.
    fn show_overlay(&self, id: u64);
    /// Inicia a pergunta por voz se o turno for de voz. Chamado SOB o lock do `Hub`, no mesmo trecho
    /// que abre o pedido: nenhuma resolução entra no meio, então um id já resolvido nunca inicia voz.
    /// Não pode chamar o `Hub`.
    fn voice_begin(&self, id: u64, turn_id: u64, fala: &str);
    /// A confirmação terminou (por qualquer via): a voz para de falar/ouvir por causa dela, e a ilha em
    /// segundo plano não volta ao painel.
    /// Chamado depois de soltar o lock do `Hub`; sempre posterior ao `voice_begin` do mesmo id.
    fn voice_ended(&self, id: u64);
    /// O processo `client_pid` (do outro lado do pipe) é descendente de `root_pid` (o `claude` do worker)?
    fn client_belongs(&self, client_pid: u32, root_pid: u32) -> bool;
    /// Motivo (para o modelo) de o `ver_tela` não poder rodar agora; evita perguntar à toa.
    fn screen_unavailable(&self) -> Option<String> {
        None
    }
    /// Captura a tela (bloqueante). Só é chamado depois da aprovação.
    fn screen_frames(&self, _segundos: u8) -> Result<Vec<Quadro>, String> {
        Err("captura de tela indisponível".into())
    }
    /// Valida um pedido de memória e devolve o texto do fato, para mostrar ao usuário.
    fn memory_check(&self, _acao: Acao, _entrada: &serde_json::Value) -> Result<String, String> {
        Err("memória indisponível".into())
    }
    /// Valida uma busca no histórico e a descreve, para mostrar ao usuário.
    fn history_check(&self, _entrada: &serde_json::Value) -> Result<String, String> {
        Err("histórico indisponível".into())
    }
    /// Busca no histórico (bloqueante): os trechos e se algum veio de conversa com conteúdo externo.
    fn history_search(&self, _entrada: &serde_json::Value) -> Result<(String, bool), String> {
        Err("histórico indisponível".into())
    }
    /// Grava ou apaga o fato (bloqueante). Só é chamado depois da aprovação.
    fn memory_apply(&self, _acao: Acao, _entrada: &serde_json::Value) -> Result<String, String> {
        Err("memória indisponível".into())
    }
}

/// `segundos` do `ver_tela`, limitado a 0–10.
fn screen_seconds(entrada: &serde_json::Value) -> u8 {
    entrada
        .get("segundos")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
        .clamp(0, crate::vision::MAX_SECONDS.into()) as u8
}

pub struct Hub {
    ui: Arc<dyn Ui>,
    mode: ConfirmMode,
    timeout: Duration,
    barrier_timeout: Duration,
    state: Mutex<State>,
}

impl Hub {
    pub fn new(ui: Arc<dyn Ui>, mode: ConfirmMode) -> Arc<Hub> {
        Self::with_timeouts(ui, mode, CONFIRM_TIMEOUT, BARRIER_TIMEOUT)
    }

    pub fn with_timeouts(
        ui: Arc<dyn Ui>,
        mode: ConfirmMode,
        timeout: Duration,
        barrier_timeout: Duration,
    ) -> Arc<Hub> {
        Arc::new(Hub {
            ui,
            mode,
            timeout,
            barrier_timeout,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Emite o `confirm-end` (sob o lock, para ficar em ordem com o `confirm`).
    fn emit_end(&self, r: &Resolved) {
        self.ui.emit(
            "spark://confirm-end",
            json!({"id": r.id, "aprovado": r.decision.aprovado, "motivo": r.decision.via.as_str()}),
        );
    }

    fn finish(&self, r: Option<Resolved>) -> bool {
        match r {
            Some(r) => {
                self.ui.voice_ended(r.id);
                true
            }
            None => false,
        }
    }

    fn resolve_with(&self, f: impl FnOnce(&mut State) -> Option<Resolved>) -> bool {
        let r = {
            let mut st = self.lock();
            let r = f(&mut st);
            if let Some(r) = &r {
                self.emit_end(r);
            }
            r
        };
        self.finish(r)
    }

    pub fn begin_turn(&self, turn_id: u64, token: &str, pid: Option<u32>) {
        // Resolve um pendente esquecido de um turno anterior antes de registrar o novo.
        self.resolve_with(|st| {
            let r = st.cancel_turn(Instant::now());
            st.begin_turn(turn_id, token, pid);
            r
        });
    }

    pub fn end_turn(&self, turn_id: u64) {
        self.resolve_with(|st| st.end_turn(turn_id, Instant::now()));
    }

    /// Reset, promoção, interrupção ou shutdown: nega o pendente e esquece o turno.
    pub fn cancel_all(&self) {
        self.resolve_with(|st| st.cancel_turn(Instant::now()));
    }

    /// `content_block_start` de `tool_use` lido do worker `token`, antes de qualquer outra checagem.
    pub fn observe_tool(&self, token: &str, name: &str) {
        self.lock().observe_tool(token, name);
    }

    /// `tool_use` completo (mensagem `assistant`). `credit`: pode virar crédito de barreira (falso na
    /// drenagem de resíduos do início do turno, que não pertencem ao turno novo).
    pub fn observe_call(&self, token: &str, name: &str, input: &serde_json::Value, credit: bool) {
        self.lock().observe_call(token, name, input, credit);
    }

    /// O worker foi descartado: a contaminação dele vai junto.
    pub fn forget_worker(&self, token: &str) {
        self.lock().forget_worker(token);
    }

    pub fn paused(&self, turn_id: u64) -> Duration {
        self.lock().paused(turn_id, Instant::now())
    }

    pub fn has_pending(&self) -> bool {
        self.pending_id().is_some()
    }

    pub fn pending_id(&self) -> Option<u64> {
        self.lock().pending_id()
    }

    /// Reenvia o pedido pendente (mesmo id, prazo restante). Sob o lock: nunca sai depois do
    /// `confirm-end` dele.
    pub fn resend_pending(&self) {
        let st = self.lock();
        if let Some(card) = st.card_to_resend(Instant::now(), self.timeout) {
            self.ui.emit("spark://confirm", card);
        }
    }

    /// Resolve o pedido `id` (id desconhecido/antigo = ignora). `true` se resolveu.
    pub fn resolve(&self, id: u64, aprovado: bool, via: Via) -> bool {
        self.resolve_with(|st| st.resolve(id, aprovado, via, Instant::now()))
    }

    /// Nega o pedido pendente (ex.: overlay escondido).
    pub fn deny_pending(&self, via: Via) -> bool {
        self.resolve_with(|st| st.resolve_current(via, Instant::now()))
    }

    /// Trata um pedido do `spark-mcp`: decide e, no `ver_tela` aprovado, captura e anexa as imagens.
    pub async fn handle(&self, req: Request, client_pid: Option<u32>) -> Response {
        if req.acao.is_memory() {
            return self.handle_memory(req, client_pid).await;
        }
        if req.acao == Acao::BuscarConversas {
            return self.handle_history(req, client_pid).await;
        }
        if req.acao != Acao::VerTela {
            return self.decide(req, client_pid, None).await;
        }
        if let Some(m) = self.ui.screen_unavailable() {
            return Response::failed(m);
        }
        let token = req.token.clone();
        let segundos = screen_seconds(&req.entrada);
        let mut resp = self.decide(req, client_pid, None).await;
        if !resp.aprovado {
            return resp;
        }
        let ui = self.ui.clone();
        let frames = tokio::task::spawn_blocking(move || ui.screen_frames(segundos)).await;
        // Turno cancelado durante a captura: as imagens não saem.
        if let Err(m) = self.lock().worker_pid(&token) {
            return Response::denied(m);
        }
        match frames {
            Ok(Ok(q)) => resp.imagens = q,
            Ok(Err(m)) => return Response::failed(m),
            Err(_) => return Response::failed("Falha ao capturar a tela.".into()),
        }
        resp
    }

    /// `lembrar` e `esquecer`. O que o usuário confirma vem da `entrada` e da própria memória, nunca do texto
    /// mandado pelo cliente; por voz o fato é lido em voz alta, porque ele pode não estar olhando a tela.
    async fn handle_memory(&self, mut req: Request, client_pid: Option<u32>) -> Response {
        // Quem não é o worker do turno não fica sabendo nem o que há na memória.
        if let Err(m) = self.authenticate(&req.token, client_pid) {
            return Response::denied(m);
        }
        let fato = match self.ui.memory_check(req.acao, &req.entrada) {
            Ok(f) => f,
            Err(m) => return Response::failed(m),
        };
        let forget = req.acao == Acao::Esquecer;
        req.descricao = if forget {
            "Apagar da memória?".into()
        } else {
            "Guardar na memória?".into()
        };
        let verbo = if forget { "apagar" } else { "guardar" };
        let fala = format!("Posso {verbo} isto na memória? {fato}");
        req.alvo = fato;
        let (token, acao, entrada) = (req.token.clone(), req.acao, req.entrada.clone());
        let resp = self.decide(req, client_pid, Some(fala)).await;
        if !resp.aprovado {
            return resp;
        }
        // Turno cancelado depois da aprovação: nada é gravado.
        if let Err(m) = self.lock().worker_pid(&token) {
            return Response::denied(m);
        }
        let ui = self.ui.clone();
        match tokio::task::spawn_blocking(move || ui.memory_apply(acao, &entrada)).await {
            Ok(Ok(texto)) => Response {
                texto: Some(texto),
                ..resp
            },
            Ok(Err(m)) => Response::failed(m),
            Err(_) => Response::failed("Falha ao mudar a memória.".into()),
        }
    }

    /// `buscar_conversas`. Depois da web, pergunta: uma página poderia querer levar embora o que você conversou.
    async fn handle_history(&self, mut req: Request, client_pid: Option<u32>) -> Response {
        if let Err(m) = self.authenticate(&req.token, client_pid) {
            return Response::denied(m);
        }
        req.alvo = match self.ui.history_check(&req.entrada) {
            Ok(d) => d,
            Err(m) => return Response::failed(m),
        };
        req.descricao = "Procurar nas conversas antigas?".into();
        let (token, entrada) = (req.token.clone(), req.entrada.clone());
        let resp = self.decide(req, client_pid, None).await;
        if !resp.aprovado {
            return resp;
        }
        let ui = self.ui.clone();
        let (texto, external) =
            match tokio::task::spawn_blocking(move || ui.history_search(&entrada)).await {
                Ok(Ok(r)) => r,
                Ok(Err(m)) => return Response::failed(m),
                Err(_) => return Response::failed("Falha ao buscar no histórico.".into()),
            };
        // A marca entra ANTES de os trechos saírem daqui.
        if let Err(m) = self.lock().deliver_history(&token, external) {
            return Response::denied(m);
        }
        Response {
            texto: Some(texto),
            ..resp
        }
    }

    /// O contexto do worker `token` tem conteúdo externo (web, tela ou histórico com eles)?
    pub fn saw_external(&self, token: &str) -> bool {
        self.lock().saw_external(token)
    }

    /// O cliente tem de ser descendente do processo `claude` do worker dono do token, em turno.
    fn authenticate(&self, token: &str, client_pid: Option<u32>) -> Result<(), Motivo> {
        let root = self.lock().worker_pid(token)?;
        match (root, client_pid) {
            (Some(root), Some(client)) if self.ui.client_belongs(client, root) => Ok(()),
            _ => Err(Motivo::Invalido),
        }
    }

    /// Decide um pedido. `client_pid`: processo do outro lado do pipe (ausente = negado). `fala`: a pergunta
    /// por voz, quando não é o próprio título.
    async fn decide(
        &self,
        req: Request,
        client_pid: Option<u32>,
        fala: Option<String>,
    ) -> Response {
        let titulo = sanitize(&req.descricao);
        let detalhe = sanitize(&req.alvo);
        if titulo.is_empty() || detalhe.is_empty() {
            return Response::denied(Motivo::Invalido);
        }
        if let Err(m) = self.authenticate(&req.token, client_pid) {
            return Response::denied(m);
        }
        // Barreira: o `tool_use` completo desta MESMA chamada (ferramenta + entrada) precisa já ter
        // sido lido do stdout; só então o núcleo sabe que todos os WebSearch/WebFetch anteriores
        // foram vistos. Verificar, casar, consumir e decidir acontecem numa única seção crítica.
        // Sem correspondência no prazo, pergunta ao usuário (nunca aprova).
        let deadline = Instant::now() + self.barrier_timeout;
        enum Step {
            Done(Response),
            Wait,
            Opened(u64, oneshot::Receiver<Decision>),
        }
        let (id, mut rx) = loop {
            let step = {
                let mut st = self.lock();
                let last = Instant::now() >= deadline;
                match st.admit(&req.token, req.acao, &req.entrada, self.mode, last) {
                    Admit::Deny(m) => Step::Done(Response::denied(m)),
                    Admit::Approve => Step::Done(Response::approved()),
                    Admit::Wait => Step::Wait,
                    Admit::Ask(turn_id) => {
                        let (id, rx) = st.open(turn_id, Instant::now());
                        let card = json!({
                            "id": id,
                            "turn_id": turn_id,
                            "acao": req.acao,
                            "titulo": titulo,
                            "detalhe": detalhe,
                            "expira_ms": self.timeout.as_millis() as u64,
                        });
                        st.set_card(id, card.clone());
                        self.ui.emit("spark://confirm", card);
                        self.ui
                            .voice_begin(id, turn_id, fala.as_deref().unwrap_or(&titulo));
                        Step::Opened(id, rx)
                    }
                }
            };
            match step {
                Step::Done(r) => return r,
                Step::Wait => tokio::time::sleep(BARRIER_POLL).await,
                Step::Opened(id, rx) => break (id, rx),
            }
        };
        self.ui.show_overlay(id);
        let decision = match tokio::time::timeout(self.timeout, &mut rx).await {
            Ok(Ok(d)) => d,
            Ok(Err(_)) => Decision {
                aprovado: false,
                via: Via::Cancelado,
            },
            Err(_) => {
                // Se alguém resolveu no mesmo instante, o valor dele já está no canal.
                self.resolve(id, false, Via::Tempo);
                rx.await.unwrap_or(Decision {
                    aprovado: false,
                    via: Via::Tempo,
                })
            }
        };
        decision.response()
    }
}

// ───────────────────────── servidor do pipe ─────────────────────────

/// Lê uma linha de pedido (limitada em tamanho e tempo).
async fn read_line_limited<S: AsyncRead + Unpin>(s: &mut S) -> Result<Vec<u8>, Motivo> {
    let read = async {
        let mut r = BufReader::new(s.take(MAX_LINE as u64 + 1));
        let mut buf = Vec::new();
        r.read_until(b'\n', &mut buf)
            .await
            .map_err(|_| Motivo::Invalido)?;
        Ok::<_, Motivo>(buf)
    };
    let mut buf = tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .map_err(|_| Motivo::Invalido)??;
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.is_empty() || buf.len() > MAX_LINE {
        return Err(Motivo::Invalido);
    }
    Ok(buf)
}

/// Atende UMA conexão: um pedido, uma resposta.
pub async fn handle_conn<S: AsyncRead + AsyncWrite + Unpin>(
    hub: &Hub,
    mut s: S,
    client_pid: Option<u32>,
) {
    let resp = match read_line_limited(&mut s)
        .await
        .and_then(|l| parse_request(&l))
    {
        Ok(req) => hub.handle(req, client_pid).await,
        Err(m) => Response::denied(m),
    };
    let _ = s.write_all(resp.to_line().as_bytes()).await;
    let _ = s.flush().await;
}

/// Hex aleatório criptograficamente seguro com `bytes` bytes de entropia.
pub fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    fill_random(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    // SAFETY: `buf` é um slice válido e mutável durante a chamada.
    let st = unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if st.is_ok() {
        Ok(())
    } else {
        Err(format!("BCryptGenRandom falhou: {st:?}"))
    }
}

#[cfg(not(windows))]
fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
mod pipe {
    use super::*;
    use std::ffi::c_void;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows::core::HSTRING;

    /// DACL protegida: só SYSTEM e o dono do pipe (o usuário que roda o Spark). Sem "Everyone".
    const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;OW)";

    struct Descriptor(PSECURITY_DESCRIPTOR);

    impl Descriptor {
        fn new(sddl: &str) -> std::io::Result<Self> {
            let mut p = PSECURITY_DESCRIPTOR::default();
            // SAFETY: `p` recebe um descritor alocado pelo sistema, liberado no Drop.
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    &HSTRING::from(sddl),
                    SDDL_REVISION_1,
                    &mut p,
                    None,
                )
            }
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            Ok(Self(p))
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: alocado pelo sistema com LocalAlloc; liberado uma única vez.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }

    fn create_instance(name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
        let sd = Descriptor::new(SDDL)?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0.0,
            bInheritHandle: false.into(),
        };
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first).reject_remote_clients(true);
        // SAFETY: `sa` e o descritor vivem até o fim da chamada; o kernel copia o descritor.
        unsafe { opts.create_with_security_attributes_raw(name, &mut sa as *mut _ as *mut c_void) }
    }

    /// Cria o pipe (1ª instância exclusiva: anti-squatting) e atende conexões em segundo plano.
    /// Deve ser chamada dentro de um runtime Tokio.
    pub fn serve(name: &str, hub: Arc<Hub>) -> std::io::Result<()> {
        let first = create_instance(name, true)?;
        let name = name.to_owned();
        tokio::spawn(accept_loop(name, first, hub));
        Ok(())
    }

    /// PID do processo do outro lado da conexão.
    fn client_process_id(c: &NamedPipeServer) -> Option<u32> {
        use std::os::windows::io::AsRawHandle;
        let mut pid = 0u32;
        // SAFETY: handle de pipe vivo (`c`); `pid` é um u32 válido.
        unsafe { GetNamedPipeClientProcessId(HANDLE(c.as_raw_handle()), &mut pid) }
            .ok()
            .map(|()| pid)
    }

    async fn accept_loop(name: String, mut server: NamedPipeServer, hub: Arc<Hub>) {
        let limit = Arc::new(tokio::sync::Semaphore::new(MAX_CONNS));
        loop {
            let connected = server.connect().await;
            // Antes de atender, deixa já uma nova instância esperando (vários spark-mcp).
            let next = match create_instance(&name, false) {
                Ok(n) => n,
                Err(e) => {
                    log::warn!("canal de confirmação encerrado: {e}");
                    return;
                }
            };
            let client = std::mem::replace(&mut server, next);
            if connected.is_err() {
                continue;
            }
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                continue; // excesso de conexões: descarta (o cliente falha fechado)
            };
            let client_pid = client_process_id(&client);
            let hub = hub.clone();
            tokio::spawn(async move {
                handle_conn(&hub, client, client_pid).await;
                drop(permit);
            });
        }
    }
}

#[cfg(windows)]
pub use pipe::serve;

#[cfg(not(windows))]
pub fn serve(_name: &str, _hub: Arc<Hub>) -> std::io::Result<()> {
    Err(std::io::Error::other("pipe nomeado só existe no Windows"))
}

/// Nome aleatório do pipe.
pub fn new_pipe_name() -> Result<String, String> {
    Ok(format!(r"\\.\pipe\spark-confirm-{}", random_hex(16)?))
}

// ───────────────────────── identidade do cliente ─────────────────────────

/// `pid` é descendente estrito de `root` (cadeia de pais com `parent_of`, limitada contra ciclos e
/// reuso de PID)?
pub fn is_descendant(pid: u32, root: u32, parent_of: impl Fn(u32) -> Option<u32>) -> bool {
    let mut cur = pid;
    for _ in 0..32 {
        match parent_of(cur) {
            Some(p) if p == root && p != 0 => return true,
            Some(p) if p != 0 && p != cur => cur = p,
            _ => return false,
        }
    }
    false
}

/// Tabela pid → pid do pai (foto dos processos).
#[cfg(windows)]
fn process_parents() -> HashMap<u32, u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut map = HashMap::new();
    // SAFETY: snapshot e entrada válidos durante as chamadas; o handle é fechado ao final.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            map.insert(e.th32ProcessID, e.th32ParentProcessID);
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    map
}

#[cfg(not(windows))]
fn process_parents() -> HashMap<u32, u32> {
    HashMap::new()
}

/// Versão com o SO: `pid` é descendente de `root`?
pub fn is_descendant_os(pid: u32, root: u32) -> bool {
    let map = process_parents();
    is_descendant(pid, root, |p| map.get(&p).copied())
}

// ───────────────────────── Tauri ─────────────────────────

struct TauriUi(AppHandle);

impl Ui for TauriUi {
    fn emit(&self, event: &'static str, payload: serde_json::Value) {
        if let Err(e) = self.0.emit(event, payload) {
            log::debug!("falha ao emitir {event}: {e}");
        }
    }

    fn show_overlay(&self, id: u64) {
        crate::show_confirm(&self.0, id);
    }

    fn voice_begin(&self, id: u64, turn_id: u64, fala: &str) {
        crate::voice::start_confirm(&self.0, id, turn_id, fala);
    }

    fn voice_ended(&self, id: u64) {
        crate::voice::confirm_ended(&self.0, id);
        crate::island::on_confirm_end(&self.0);
    }

    fn client_belongs(&self, client_pid: u32, root_pid: u32) -> bool {
        is_descendant_os(client_pid, root_pid)
    }

    fn screen_unavailable(&self) -> Option<String> {
        (!crate::vision::enabled()).then(|| crate::vision::MSG_OFF.into())
    }

    fn screen_frames(&self, segundos: u8) -> Result<Vec<Quadro>, String> {
        crate::vision::frames(segundos)
    }

    fn memory_check(&self, acao: Acao, entrada: &serde_json::Value) -> Result<String, String> {
        crate::memory::check(&self.0, acao, entrada)
    }

    fn memory_apply(&self, acao: Acao, entrada: &serde_json::Value) -> Result<String, String> {
        crate::memory::apply(&self.0, acao, entrada)
    }

    fn history_check(&self, entrada: &serde_json::Value) -> Result<String, String> {
        crate::history::check(&self.0, entrada)
    }

    fn history_search(&self, entrada: &serde_json::Value) -> Result<(String, bool), String> {
        crate::history::search(&self.0, entrada)
    }
}

/// Cria o `Hub` e o registra como estado do Tauri. Deve rodar antes do motor.
pub fn setup(app: &AppHandle, mode: ConfirmMode) -> Arc<Hub> {
    let hub = Hub::new(Arc::new(TauriUi(app.clone())), mode);
    app.manage(hub.clone());
    hub
}

/// Sobe o servidor do pipe e devolve o nome (ou `None` se falhar: o `spark-mcp` então nega tudo).
pub fn start_server(hub: &Arc<Hub>) -> Option<String> {
    let name = match new_pipe_name() {
        Ok(n) => n,
        Err(e) => {
            log::warn!("sem nome aleatório para o canal de confirmação: {e}");
            return None;
        }
    };
    let hub = hub.clone();
    let n = name.clone();
    let res = tauri::async_runtime::block_on(async move { serve(&n, hub) });
    match res {
        Ok(()) => Some(name),
        Err(e) => {
            log::warn!("canal de confirmação indisponível: {e}");
            None
        }
    }
}

fn hub_of(app: &AppHandle) -> Option<Arc<Hub>> {
    app.try_state::<Arc<Hub>>().map(|h| h.inner().clone())
}

/// Há confirmação pendente? (o overlay não se esconde ao perder o foco)
pub fn has_pending(app: &AppHandle) -> bool {
    hub_of(app).is_some_and(|h| h.has_pending())
}

/// Id do pedido pendente.
pub fn pending_id(app: &AppHandle) -> Option<u64> {
    hub_of(app).and_then(|h| h.pending_id())
}

/// O overlay foi escondido: nega a confirmação pendente (`usuario`).
pub fn on_overlay_hidden(app: &AppHandle) {
    if let Some(h) = hub_of(app) {
        h.deny_pending(Via::Usuario);
    }
}

/// Resposta falada: só a lista fechada aprova; vazio/qualquer outra coisa = negado.
pub fn answer_by_voice(app: &AppHandle, id: u64, texto: &str) {
    if let Some(h) = hub_of(app) {
        h.resolve(id, is_yes(texto), Via::Voz);
    }
}

/// "Spark" dito durante a escuta da confirmação `id`: negada como `cancelado` (garante a negação
/// mesmo que o cancelamento do turno não alcance o pendente).
pub fn deny_by_wake_word(app: &AppHandle, id: u64) {
    if let Some(h) = hub_of(app) {
        h.resolve(id, false, Via::Cancelado);
    }
}

#[tauri::command]
pub fn confirm_action(id: u64, aprovado: bool, hub: TauriState<'_, Arc<Hub>>) {
    hub.resolve(id, aprovado, Via::Usuario);
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "tok-worker";

    #[test]
    fn mode_from_config() {
        #[derive(Deserialize)]
        struct C {
            #[serde(default)]
            m: ConfirmMode,
        }
        let p = |s: &str| serde_json::from_str::<C>(s).unwrap().m;
        assert_eq!(p("{}"), ConfirmMode::Auto);
        assert_eq!(p(r#"{"m":"auto"}"#), ConfirmMode::Auto);
        assert_eq!(p(r#"{"m":"sempre"}"#), ConfirmMode::Sempre);
        assert_eq!(p(r#"{"m":"nunca"}"#), ConfirmMode::Sempre, "sem desligar");
    }

    #[test]
    fn sanitiza() {
        assert_eq!(sanitize("a\u{202E}b\nc\u{2067}d\u{0}"), "abcd");
        let l = sanitize(&"x".repeat(900));
        assert_eq!(l.chars().count(), MAX_TEXT);
        assert!(l.ends_with('…'));
    }

    #[test]
    fn parse_pedido() {
        let ok = br#"{"token":"t","acao":"abrir_url","alvo":"a","descricao":"d"}"#;
        let r = parse_request(ok).unwrap();
        assert_eq!(r.acao, Acao::AbrirUrl);
        // ação desconhecida, token vazio, JSON ruim, campos faltando, grande demais
        for bad in [
            &br#"{"token":"t","acao":"formatar","alvo":"a","descricao":"d"}"#[..],
            br#"{"token":"","acao":"abrir_url","alvo":"a","descricao":"d"}"#,
            b"nao e json",
            br#"{"token":"t","acao":"abrir_url"}"#,
            b"",
        ] {
            assert_eq!(parse_request(bad), Err(Motivo::Invalido));
        }
        let mut grande = ok.to_vec();
        grande.extend(std::iter::repeat_n(b' ', MAX_LINE));
        assert_eq!(parse_request(&grande), Err(Motivo::Invalido));
    }

    #[test]
    fn resposta_serializa() {
        assert_eq!(Response::approved().to_line(), "{\"aprovado\":true}\n");
        assert_eq!(
            Response::denied(Motivo::SemTurno).to_line(),
            "{\"aprovado\":false,\"motivo\":\"sem_turno\"}\n"
        );
        assert_eq!(
            Decision {
                aprovado: false,
                via: Via::Voz
            }
            .response(),
            Response::denied(Motivo::Usuario)
        );
    }

    const TOOL: &str = "mcp__spark__abrir_app";

    #[test]
    fn policy_contaminacao_vale_para_tudo() {
        assert!(!needs_ask(ConfirmMode::Auto, false));
        assert!(needs_ask(ConfirmMode::Auto, true));
        assert!(needs_ask(ConfirmMode::Sempre, false));
        assert!(needs_ask(ConfirmMode::Sempre, true));
    }

    #[test]
    fn matcher_lista_fechada_aprova() {
        for t in [
            "sim",
            "Sim.",
            "sim pode",
            "pode",
            "Pode sim!",
            "pode abrir",
            "pode mudar",
            "confirma",
            "Confirmo!",
            "confirmado",
            "claro",
            "claro que sim",
            "ok",
            "Isso.",
            "sim, por favor",
            "pode ir",
            "manda",
            "  PODE   ABRIR… ",
        ] {
            assert!(is_yes(t), "{t}");
        }
    }

    #[test]
    fn matcher_qualquer_outra_coisa_nega() {
        for t in [
            "",
            "   ",
            "não",
            "Não.",
            "sim não",
            "sim, não",
            "pode não",
            "claro que não",
            "pode ser perigoso",
            "pode ser",
            "o que é isso",
            "isso é um site de que",
            "sim pode abrir o site",
            "sim sim",
            "abre",
            "hum",
            "talvez",
            "cancela",
            "sim pode mas antes me diga o que é",
        ] {
            assert!(!is_yes(t), "{t}");
        }
        assert_eq!(normalize_speech("  Sim,   PODE!! "), "sim pode");
        assert_eq!(normalize_speech("Não é ação"), "nao e acao");
    }

    #[test]
    fn palavra_de_ativacao_na_transcricao() {
        for t in [
            "Spark",
            "spark,",
            "Espark",
            "Spark cancela",
            "ei SPARK!",
            "sim spark",
        ] {
            assert!(mentions_wake_word(t), "{t}");
        }
        for t in ["sim", "pode abrir", "", "faísca"] {
            assert!(!mentions_wake_word(t), "{t}");
        }
    }

    fn st(token: &str) -> State {
        let mut s = State::default();
        s.begin_turn(1, token, Some(100));
        s
    }

    fn open_in(tool_acao: Acao) -> serde_json::Value {
        match tool_acao {
            Acao::DefinirVolume => json!({"nivel": 10}),
            Acao::VerTela => json!({"segundos": 5}),
            Acao::Lembrar => json!({"fato": "Mora em Recife"}),
            Acao::Esquecer => json!({"numero": 3}),
            _ => json!({"alvo": "x"}),
        }
    }

    fn tool_de(a: Acao) -> &'static str {
        match a {
            Acao::DefinirVolume => "mcp__spark__definir_volume",
            Acao::VerTela => "mcp__spark__ver_tela",
            Acao::Lembrar => "mcp__spark__lembrar",
            Acao::Esquecer => "mcp__spark__esquecer",
            _ => TOOL,
        }
    }

    fn adm(s: &mut State, token: &str, a: Acao, mode: ConfirmMode, last: bool) -> Admit {
        s.admit(token, a, &open_in(a), mode, last)
    }

    fn credito(s: &mut State, token: &str, a: Acao) {
        s.observe_call(token, tool_de(a), &open_in(a), true);
    }

    #[test]
    fn admit_exige_turno_e_token() {
        let now = Instant::now();
        let mut s = State::default();
        let auto = ConfirmMode::Auto;
        assert_eq!(
            adm(&mut s, T, Acao::AbrirApp, auto, true),
            Admit::Deny(Motivo::SemTurno),
            "sem turno em andamento"
        );
        s.begin_turn(1, T, Some(100));
        credito(&mut s, T, Acao::AbrirApp);
        assert_eq!(
            adm(&mut s, "outro", Acao::AbrirApp, auto, true),
            Admit::Deny(Motivo::SemTurno),
            "token de outro worker (reserva)"
        );
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, true), Admit::Approve);
        s.end_turn(1, now);
        assert_eq!(
            adm(&mut s, T, Acao::AbrirApp, auto, true),
            Admit::Deny(Motivo::SemTurno)
        );
    }

    #[test]
    fn contaminacao_e_por_worker_e_persiste_entre_turnos() {
        let auto = ConfirmMode::Auto;
        let mut s = State::default();
        // visto SEM turno corrente (ex.: drenagem antes do turno): não se perde
        s.observe_tool(T, "WebFetch");
        s.begin_turn(1, T, Some(100));
        for a in [
            Acao::AbrirUrl,
            Acao::AbrirApp,
            Acao::AbrirPasta,
            Acao::AbrirConfiguracoes,
            Acao::DefinirVolume,
        ] {
            assert_eq!(adm(&mut s, T, a, auto, true), Admit::Ask(1), "{a:?}");
        }
        // outro turno do mesmo worker continua contaminado
        s.end_turn(1, Instant::now());
        s.begin_turn(2, T, Some(100));
        assert_eq!(
            adm(&mut s, T, Acao::DefinirVolume, auto, true),
            Admit::Ask(2)
        );
        // outro worker não é afetado
        let mut s2 = State::default();
        s2.observe_tool("w1", "WebSearch");
        s2.begin_turn(1, "w2", Some(100));
        credito(&mut s2, "w2", Acao::AbrirApp);
        assert_eq!(
            adm(&mut s2, "w2", Acao::AbrirApp, auto, true),
            Admit::Approve
        );
        // reset/promoção descarta o worker
        s.forget_worker(T);
        s.begin_turn(3, T, Some(100));
        credito(&mut s, T, Acao::AbrirApp);
        // (token aposentado: um turno novo com ele não ressuscita crédito nem contaminação)
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, true), Admit::Ask(3));
    }

    #[test]
    fn worker_aposentado_ignora_eventos_tardios() {
        let mut s = State::default();
        s.begin_turn(1, T, Some(100));
        s.forget_worker(T);
        // o `drive` antigo ainda lê eventos do worker descartado
        s.observe_tool(T, "WebFetch");
        s.observe_call(T, TOOL, &json!({"alvo":"x"}), true);
        assert!(!s.contaminated(T, Acao::AbrirApp), "nada recria a entrada");
        assert!(!s.workers.contains_key(T));
        assert!(s.retired.contains(T));
    }

    #[test]
    fn barreira_casa_ferramenta_e_entrada_exatas_e_consome() {
        let auto = ConfirmMode::Auto;
        let mut s = st(T);
        // sem crédito: espera; no fim pergunta (nunca aprova)
        assert_eq!(adm(&mut s, T, Acao::AbrirUrl, auto, false), Admit::Wait);
        assert_eq!(adm(&mut s, T, Acao::AbrirUrl, auto, true), Admit::Ask(1));
        // crédito de OUTRA ferramenta ou de OUTRA entrada não vale
        s.observe_call(T, "mcp__spark__definir_volume", &json!({"nivel": 10}), true);
        s.observe_call(T, TOOL, &json!({"alvo": "outro"}), true);
        assert_eq!(adm(&mut s, T, Acao::AbrirUrl, auto, true), Admit::Ask(1));
        // crédito exato (ordem de chaves e null não importam) aprova e é consumido
        s.observe_call(T, TOOL, &json!({"alvo": "x", "extra": null}), true);
        assert_eq!(adm(&mut s, T, Acao::AbrirUrl, auto, false), Admit::Approve);
        assert_eq!(adm(&mut s, T, Acao::AbrirUrl, auto, false), Admit::Wait);
        // tool_use que falhou antes de pedir (alvo inválido) deixa crédito que NÃO serve a outra entrada
        s.observe_call(T, TOOL, &json!({"alvo": "inválido & x"}), true);
        s.observe_call(T, TOOL, &json!({"alvo": "x"}), true);
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, true), Admit::Approve);
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, false), Admit::Wait);
        // volume tem a sua própria ferramenta
        credito(&mut s, T, Acao::DefinirVolume);
        assert_eq!(
            adm(&mut s, T, Acao::DefinirVolume, auto, true),
            Admit::Approve
        );
    }

    #[test]
    fn creditos_descartados_no_inicio_e_no_fim_do_turno_e_fora_de_turno() {
        let auto = ConfirmMode::Auto;
        let mut s = State::default();
        // fora de turno: não vira crédito
        credito(&mut s, T, Acao::AbrirApp);
        s.begin_turn(1, T, Some(100));
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, false), Admit::Wait);
        // sobra do turno 1 não passa para o 2
        credito(&mut s, T, Acao::AbrirApp);
        s.end_turn(1, Instant::now());
        s.begin_turn(2, T, Some(100));
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, false), Admit::Wait);
        // drenagem (credit=false) não cria crédito
        s.observe_call(T, TOOL, &open_in(Acao::AbrirApp), false);
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, false), Admit::Wait);
        // cancelamento descarta
        credito(&mut s, T, Acao::AbrirApp);
        s.cancel_turn(Instant::now());
        s.begin_turn(3, T, Some(100));
        assert_eq!(adm(&mut s, T, Acao::AbrirApp, auto, false), Admit::Wait);
    }

    #[test]
    fn modo_sempre_pergunta_sem_precisar_de_barreira() {
        let mut s = st(T);
        assert_eq!(
            adm(&mut s, T, Acao::AbrirApp, ConfirmMode::Sempre, false),
            Admit::Ask(1)
        );
    }

    #[test]
    fn pid_do_worker_so_para_o_dono_do_turno() {
        let s = st(T);
        assert_eq!(s.worker_pid(T), Ok(Some(100)));
        assert_eq!(s.worker_pid("outro"), Err(Motivo::SemTurno));
    }

    #[test]
    fn descendencia_de_processos() {
        use std::collections::HashMap;
        // 10 (claude) → 20 (shim) → 30 (spark-mcp); 40 é de outro lugar
        let m: HashMap<u32, u32> = [(30, 20), (20, 10), (10, 1), (40, 1), (50, 50)].into();
        let p = |x: u32| m.get(&x).copied();
        assert!(is_descendant(30, 10, p), "neto");
        assert!(is_descendant(20, 10, p), "filho direto");
        assert!(!is_descendant(10, 10, p), "não é descendente de si mesmo");
        assert!(!is_descendant(40, 10, p), "fora da árvore");
        assert!(!is_descendant(99, 10, p), "pid desconhecido");
        assert!(!is_descendant(50, 10, p), "ciclo não trava");
        assert!(!is_descendant(30, 0, p), "raiz 0 nunca vale");
    }

    #[cfg(windows)]
    #[test]
    fn descendencia_com_processos_reais() {
        let eu = std::process::id();
        let mut filho = std::process::Command::new("cmd")
            .args(["/c", "ping -n 3 127.0.0.1 >nul"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(is_descendant_os(filho.id(), eu), "filho real");
        assert!(!is_descendant_os(eu, filho.id()), "ao contrário não");
        assert!(!is_descendant_os(filho.id(), filho.id()));
        let _ = filho.kill();
        let _ = filho.wait();
    }

    #[test]
    fn um_pendente_por_vez_e_id_antigo() {
        let now = Instant::now();
        let mut s = st(T);
        let (id, _rx) = s.open(1, now);
        assert_eq!(
            s.admit(T, Acao::AbrirApp, &json!(null), ConfirmMode::Auto, true),
            Admit::Deny(Motivo::Cancelado)
        );
        assert!(s.resolve(id + 1, true, Via::Usuario, now).is_none());
        assert!(s.resolve(id, true, Via::Usuario, now).is_some());
        assert!(
            s.resolve(id, true, Via::Usuario, now).is_none(),
            "id já resolvido"
        );
        assert_eq!(s.pending_id(), None);
    }

    #[test]
    fn resolve_entrega_decisao_e_acumula_pausa() {
        let t0 = Instant::now();
        let mut s = st(T);
        let (id, mut rx) = s.open(1, t0);
        let t1 = t0 + Duration::from_secs(7);
        assert_eq!(s.paused(1, t1), Duration::from_secs(7), "em andamento");
        let r = s.resolve(id, true, Via::Voz, t1).unwrap();
        assert_eq!(
            r.decision,
            Decision {
                aprovado: true,
                via: Via::Voz
            }
        );
        assert_eq!(rx.try_recv().unwrap(), r.decision);
        let t2 = t1 + Duration::from_secs(50);
        assert_eq!(s.paused(1, t2), Duration::from_secs(7), "acumulado");
        let (id2, _rx2) = s.open(1, t2);
        s.resolve(id2, false, Via::Tempo, t2 + Duration::from_secs(3));
        assert_eq!(
            s.paused(1, t2 + Duration::from_secs(99)),
            Duration::from_secs(10)
        );
        assert_eq!(s.paused(2, t2), Duration::ZERO);
    }

    #[test]
    fn cancelamento_nega_pendente_e_esquece_turno() {
        let now = Instant::now();
        let mut s = st(T);
        let (_id, mut rx) = s.open(1, now);
        let r = s.cancel_turn(now).unwrap();
        assert_eq!(r.decision.via, Via::Cancelado);
        assert!(!r.decision.aprovado);
        assert_eq!(rx.try_recv().unwrap(), r.decision);
        assert_eq!(
            s.admit(T, Acao::AbrirApp, &json!(null), ConfirmMode::Auto, true),
            Admit::Deny(Motivo::SemTurno)
        );
        assert!(s.cancel_turn(now).is_none());
    }

    #[test]
    fn fim_de_turno_so_do_turno_certo() {
        let now = Instant::now();
        let mut s = st(T);
        let (_id, _rx) = s.open(1, now);
        assert!(
            s.end_turn(2, now).is_none(),
            "turno antigo não derruba o novo"
        );
        assert!(s.pending_id().is_some());
        assert!(s.end_turn(1, now).is_some());
    }

    #[test]
    fn random_hex_unico_e_com_tamanho() {
        let a = random_hex(16).unwrap();
        let b = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert!(
            new_pipe_name()
                .unwrap()
                .starts_with(r"\\.\pipe\spark-confirm-")
        );
    }

    // ── Hub com Ui falsa ──

    #[derive(Default)]
    struct FakeUi {
        events: Mutex<Vec<(&'static str, serde_json::Value)>>,
        voice: Mutex<Vec<(&'static str, u64)>>,
        /// `segundos` de cada captura feita.
        shots: Mutex<Vec<u8>>,
        vision_off: bool,
        /// Pedidos de memória executados.
        memory: Mutex<Vec<Acao>>,
        /// O que a voz pergunta.
        falas: Mutex<Vec<String>>,
    }

    impl Ui for FakeUi {
        fn emit(&self, event: &'static str, payload: serde_json::Value) {
            self.events.lock().unwrap().push((event, payload));
        }
        fn show_overlay(&self, _: u64) {
            self.events.lock().unwrap().push(("show", json!(null)));
        }
        fn voice_begin(&self, id: u64, _t: u64, fala: &str) {
            self.falas.lock().unwrap().push(fala.into());
            self.voice.lock().unwrap().push(("begin", id));
        }
        fn voice_ended(&self, id: u64) {
            self.voice.lock().unwrap().push(("ended", id));
        }
        fn client_belongs(&self, _c: u32, _r: u32) -> bool {
            true
        }
        fn screen_unavailable(&self) -> Option<String> {
            self.vision_off.then(|| "desligada".into())
        }
        fn screen_frames(&self, segundos: u8) -> Result<Vec<Quadro>, String> {
            self.shots.lock().unwrap().push(segundos);
            Ok(vec![Quadro {
                rotulo: "Tela agora:".into(),
                dados: "ZA==".into(),
            }])
        }
        fn memory_check(&self, _: Acao, e: &serde_json::Value) -> Result<String, String> {
            let fato = e["fato"].as_str().ok_or("sem fato")?;
            Ok(fato.into())
        }
        fn memory_apply(&self, a: Acao, _: &serde_json::Value) -> Result<String, String> {
            self.memory.lock().unwrap().push(a);
            Ok("Guardado.".into())
        }
        fn history_check(&self, _: &serde_json::Value) -> Result<String, String> {
            Ok("\"viagem\"".into())
        }
        fn history_search(&self, e: &serde_json::Value) -> Result<(String, bool), String> {
            Ok(("trechos".into(), e["termos"] == "web"))
        }
    }

    const CLIENT: Option<u32> = Some(200);

    fn credito_hub(hub: &Hub, a: Acao) {
        hub.observe_call(T, tool_de(a), &open_in(a), true);
    }

    fn req(acao: Acao) -> Request {
        Request {
            token: T.into(),
            acao,
            entrada: open_in(acao),
            alvo: "exemplo.com — https://exemplo.com/".into(),
            descricao: "Abrir o site exemplo.com?".into(),
        }
    }

    fn nomes(ui: &FakeUi) -> Vec<&'static str> {
        ui.events.lock().unwrap().iter().map(|e| e.0).collect()
    }

    #[tokio::test]
    async fn historico_com_conteudo_externo_contamina_a_conversa() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        for (termos, externo) in [("viagem", false), ("web", true), ("web", true)] {
            let entrada = json!({"termos": termos});
            hub.observe_call(T, TOOL_HISTORY, &entrada, true);
            let mut r = req(Acao::BuscarConversas);
            r.entrada = entrada;
            let r = hub.handle(r, CLIENT).await;
            assert_eq!(r.texto.as_deref(), Some("trechos"));
            assert_eq!(hub.saw_external(T), externo);
        }
        assert!(nomes(&ui).is_empty(), "buscar de novo não pergunta");
        let st = hub.lock();
        for a in [Acao::AbrirUrl, Acao::Lembrar, Acao::VerTela] {
            assert!(st.contaminated(T, a), "{a:?}");
        }
    }

    #[tokio::test]
    async fn historico_depois_da_web_pergunta() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        hub.observe_tool(T, "WebFetch");
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::BuscarConversas), CLIENT).await });
        espera_pendente(&hub).await;
        hub.deny_pending(Via::Usuario);
        assert_eq!(t.await.unwrap(), Response::denied(Motivo::Usuario));
    }

    /// O modelo REAL procura no histórico quando precisa, e só então. Requer `npm run build:sidecar`.
    /// Rodar: `cargo test -p spark --lib -- --ignored --nocapture real_historico`
    #[cfg(windows)]
    #[tokio::test]
    #[ignore]
    async fn real_historico() {
        use crate::engine::{clock, config::DEFAULT_SYSTEM_PROMPT, parser::Parsed, process};
        use crate::history::History;
        struct Real(History);
        impl Ui for Real {
            fn emit(&self, e: &'static str, _: serde_json::Value) {
                panic!("não devia perguntar: {e}");
            }
            fn show_overlay(&self, _: u64) {}
            fn voice_begin(&self, _: u64, _: u64, _: &str) {}
            fn voice_ended(&self, _: u64) {}
            fn client_belongs(&self, c: u32, r: u32) -> bool {
                is_descendant_os(c, r)
            }
            fn history_check(&self, e: &serde_json::Value) -> Result<String, String> {
                History::check_request(e)
            }
            fn history_search(&self, e: &serde_json::Value) -> Result<(String, bool), String> {
                self.0.run_request(e)
            }
        }
        let dir = std::env::temp_dir().join(format!("spark-historico-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let h = History::open(dir.clone());
        let ago = |d| {
            let day = chrono::Local::now().date_naive() - chrono::Days::new(d);
            day.format("%Y-%m-%d").to_string()
        };
        let filme = "Recomendo A Chegada, de Denis Villeneuve.";
        h.add_for_test(
            &ago(9),
            "Me indica um filme de ficção científica?",
            filme,
            false,
        );
        let bolo = "Asse o bolo de fubá por quarenta minutos.";
        h.add_for_test(
            &ago(1),
            "Quanto tempo o bolo de fubá fica no forno?",
            bolo,
            false,
        );
        let hub = Hub::new(Arc::new(Real(h)), ConfirmMode::Auto);
        let pipe = new_pipe_name().unwrap();
        serve(&pipe, hub.clone()).unwrap();
        let exe =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/spark-mcp.exe");
        // Em paralelo não dá: o Hub tem um turno por vez.
        for (turn, pergunta, na_resposta, busca) in [
            (
                1,
                "Qual era mesmo aquele filme que você me indicou?",
                "chegada",
                true,
            ),
            (2, "O que a gente conversou ontem?", "fubá", true),
            (3, "Quanto é 7 vezes 8?", "", false),
        ] {
            let token = format!("tok-{turn}");
            let cfg = std::env::temp_dir().join(format!(
                "spark-historico-mcp-{turn}-{}.json",
                std::process::id()
            ));
            let env = json!({"SPARK_CONFIRM_PIPE": pipe, "SPARK_CONFIRM_TOKEN": token,
                "SPARK_CONFIRM_PID": std::process::id().to_string()});
            let mcp = json!({"mcpServers": {"spark": {"command": exe, "args": [], "env": env}}});
            std::fs::write(&cfg, mcp.to_string()).unwrap();
            let _cfg = process::TempFile(cfg.clone());
            let spec = process::SpawnSpec {
                claude: process::resolve_claude("claude").unwrap(),
                model: "haiku".into(),
                system_prompt: DEFAULT_SYSTEM_PROMPT.into(),
                mcp_config: Some(cfg),
            };
            let mut w = process::spawn(&spec, turn).unwrap();
            w.warm_up().await.unwrap();
            let mut io = w.io.take().unwrap();
            hub.begin_turn(turn, &token, w.pid());
            io.send(&clock::with_clock(pergunta)).await.unwrap();
            let mut buscou = false;
            let texto = loop {
                let ev = tokio::time::timeout(Duration::from_secs(45), io.rx.recv());
                match ev.await.expect("prazo").expect("claude encerrou") {
                    Parsed::ToolStart(n) => hub.observe_tool(&token, &n),
                    Parsed::ToolCalls(cs) => {
                        for (n, i) in cs {
                            println!("  {n} {i}");
                            buscou |= n == TOOL_HISTORY;
                            hub.observe_call(&token, &n, &i, true);
                        }
                    }
                    Parsed::Result(r) => break r.text,
                    _ => {}
                }
            };
            hub.end_turn(turn);
            w.kill();
            println!("{pergunta} -> {texto}\n");
            assert!(texto.to_lowercase().contains(na_resposta));
            assert_eq!(buscou, busca);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn memoria_grava_direto_sem_conteudo_externo() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        credito_hub(&hub, Acao::Lembrar);
        let r = hub.handle(req(Acao::Lembrar), CLIENT).await;
        assert_eq!(r.texto.as_deref(), Some("Guardado."));
        assert!(r.aprovado && nomes(&ui).is_empty(), "sem perguntar");
        // Pedido inválido e cliente sem identificação: nada muda e nada é perguntado.
        let mut ruim = req(Acao::Lembrar);
        ruim.entrada = json!({});
        assert!(hub.handle(ruim, CLIENT).await.erro.is_some());
        let r = hub.handle(req(Acao::Lembrar), None).await;
        assert_eq!(r, Response::denied(Motivo::Invalido));
        assert_eq!(*ui.memory.lock().unwrap(), [Acao::Lembrar]);
    }

    #[tokio::test]
    async fn memoria_depois_da_web_ou_da_tela_pergunta_mostrando_o_fato() {
        for (fonte, aprova) in [("WebFetch", false), (TOOL_SCREEN, true)] {
            let ui = Arc::new(FakeUi::default());
            let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
            hub.begin_turn(1, T, Some(100));
            hub.observe_tool(T, fonte);
            credito_hub(&hub, Acao::Lembrar);
            let h2 = hub.clone();
            // O texto do cliente ("exemplo.com") não é o que o usuário vê.
            let t = tokio::spawn(async move { h2.handle(req(Acao::Lembrar), CLIENT).await });
            espera_pendente(&hub).await;
            assert!(ui.memory.lock().unwrap().is_empty(), "nada antes do sim");
            {
                let ev = ui.events.lock().unwrap();
                let card = &ev.iter().find(|e| e.0 == "spark://confirm").unwrap().1;
                assert_eq!(card["detalhe"], "Mora em Recife");
                assert_eq!(card["titulo"], "Guardar na memória?");
            }
            assert!(ui.falas.lock().unwrap()[0].contains("Mora em Recife"));
            hub.resolve(hub.pending_id().unwrap(), aprova, Via::Usuario);
            assert_eq!(t.await.unwrap().aprovado, aprova);
            assert_eq!(ui.memory.lock().unwrap().len(), usize::from(aprova));
        }
    }

    /// O modelo REAL guarda sozinho, usa em outra conversa e esquece. Requer `npm run build:sidecar`
    /// (o build do app copia o sidecar para `target/debug`).
    /// Rodar: `cargo test -p spark --lib -- --ignored --nocapture real_memoria`
    #[cfg(windows)]
    #[tokio::test]
    #[ignore]
    async fn real_memoria() {
        use crate::engine::{config::DEFAULT_SYSTEM_PROMPT, parser::Parsed, process};
        struct Real(crate::memory::Memory);
        impl Ui for Real {
            fn emit(&self, e: &'static str, _: serde_json::Value) {
                panic!("não devia perguntar: {e}");
            }
            fn show_overlay(&self, _: u64) {}
            fn voice_begin(&self, _: u64, _: u64, _: &str) {}
            fn voice_ended(&self, _: u64) {}
            fn client_belongs(&self, c: u32, r: u32) -> bool {
                is_descendant_os(c, r)
            }
            fn memory_check(&self, a: Acao, e: &serde_json::Value) -> Result<String, String> {
                self.0.check(a, e)
            }
            fn memory_apply(&self, a: Acao, e: &serde_json::Value) -> Result<String, String> {
                self.0.apply(a, e).map(|r| r.0)
            }
        }
        let file = std::env::temp_dir().join(format!("spark-memoria-{}.json", std::process::id()));
        let _file = process::TempFile(file.clone());
        let ui = Arc::new(Real(crate::memory::Memory::open(file)));
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        let pipe = new_pipe_name().unwrap();
        serve(&pipe, hub.clone()).unwrap();
        let exe =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/spark-mcp.exe");
        // Uma conversa (processo novo) por pergunta: o que passa de uma para a outra é só a memória.
        for (turn, pergunta, na_resposta, fatos) in [
            (1, "Oi! Eu me chamo Teobaldo e sou apicultor.", "", 1..=2),
            (2, "Quanto é 7 vezes 8?", "", 1..=2),
            (3, "Qual é a minha profissão?", "apicult", 1..=2),
            (4, "Esqueça tudo o que você sabe sobre mim.", "", 0..=0),
        ] {
            let token = format!("tok-{turn}");
            let cfg = std::env::temp_dir().join(format!(
                "spark-memoria-mcp-{turn}-{}.json",
                std::process::id()
            ));
            let env = json!({"SPARK_CONFIRM_PIPE": pipe, "SPARK_CONFIRM_TOKEN": token,
                "SPARK_CONFIRM_PID": std::process::id().to_string()});
            let mcp = json!({"mcpServers": {"spark": {"command": exe, "args": [], "env": env}}});
            std::fs::write(&cfg, mcp.to_string()).unwrap();
            let _cfg = process::TempFile(cfg.clone());
            let spec = process::SpawnSpec {
                claude: process::resolve_claude("claude").unwrap(),
                model: "haiku".into(),
                system_prompt: DEFAULT_SYSTEM_PROMPT.into(),
                mcp_config: Some(cfg),
            };
            let mut w = process::spawn(&spec, turn).unwrap();
            w.warm_up().await.unwrap(); // como no motor: as ferramentas já conectadas
            let mut io = w.io.take().unwrap();
            hub.begin_turn(turn, &token, w.pid());
            io.send(&format!("{}{pergunta}", ui.0.block().unwrap_or_default()))
                .await
                .unwrap();
            let texto = loop {
                let ev = tokio::time::timeout(Duration::from_secs(45), io.rx.recv());
                match ev.await.expect("prazo").expect("claude encerrou") {
                    Parsed::ToolStart(n) => hub.observe_tool(&token, &n),
                    Parsed::ToolCalls(cs) => {
                        for (n, i) in cs {
                            println!("  {n} {i}");
                            hub.observe_call(&token, &n, &i, true);
                        }
                    }
                    Parsed::Result(r) => break r.text,
                    _ => {}
                }
            };
            hub.end_turn(turn);
            w.kill();
            let bloco = ui.0.block().unwrap_or_default();
            println!("{pergunta} -> {texto}\n{bloco}");
            let n = bloco.lines().filter(|l| l.starts_with('#')).count();
            assert!(texto.to_lowercase().contains(na_resposta) && fatos.contains(&n));
        }
    }

    #[tokio::test]
    async fn hub_aprova_direto_sem_web() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        credito_hub(&hub, Acao::AbrirUrl); // a barreira (tool_use no stdout) já chegou
        assert_eq!(
            hub.handle(req(Acao::AbrirUrl), CLIENT).await,
            Response::approved()
        );
        assert!(nomes(&ui).is_empty(), "nada perguntado");
    }

    #[tokio::test]
    async fn ver_tela_aprovado_traz_imagens_e_repete_sem_perguntar() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        for _ in 0..2 {
            hub.observe_tool(T, "mcp__spark__ver_tela");
            credito_hub(&hub, Acao::VerTela);
            let r = hub.handle(req(Acao::VerTela), CLIENT).await;
            assert!(r.aprovado && r.imagens.len() == 1, "{r:?}");
            assert!(r.to_line().contains("\"imagens\""));
        }
        assert_eq!(*ui.shots.lock().unwrap(), [5, 5]);
        assert!(nomes(&ui).is_empty(), "nada perguntado");
    }

    #[tokio::test]
    async fn ver_tela_negado_ou_desligado_nao_captura() {
        // Depois da web, pergunta; sem resposta, nega e não captura.
        let ui = Arc::new(FakeUi::default());
        let curto = Duration::from_millis(60);
        let hub = Hub::with_timeouts(ui.clone(), ConfirmMode::Auto, curto, curto);
        hub.begin_turn(1, T, Some(100));
        hub.observe_tool(T, "WebFetch");
        credito_hub(&hub, Acao::VerTela);
        let r = hub.handle(req(Acao::VerTela), CLIENT).await;
        assert_eq!(r, Response::denied(Motivo::Tempo));
        assert!(nomes(&ui).contains(&"spark://confirm"));
        assert!(ui.shots.lock().unwrap().is_empty());
        // Desligada: nem pergunta.
        let ui = Arc::new(FakeUi {
            vision_off: true,
            ..Default::default()
        });
        let hub = Hub::new(ui.clone(), ConfirmMode::Sempre);
        hub.begin_turn(1, T, Some(100));
        let r = hub.handle(req(Acao::VerTela), CLIENT).await;
        assert_eq!((r.aprovado, r.erro.as_deref()), (false, Some("desligada")));
        assert!(nomes(&ui).is_empty() && ui.shots.lock().unwrap().is_empty());
    }

    #[test]
    fn ver_a_tela_contamina_as_acoes_mas_nao_novas_olhadas() {
        let mut s = st(T);
        s.observe_tool(T, "mcp__spark__ver_tela");
        for a in [Acao::AbrirUrl, Acao::AbrirPasta, Acao::DefinirVolume] {
            assert!(s.contaminated(T, a), "{a:?}");
        }
        assert!(!s.contaminated(T, Acao::VerTela));
        s.observe_tool(T, "WebSearch");
        assert!(s.contaminated(T, Acao::VerTela));
    }

    #[test]
    fn segundos_do_ver_tela_sao_limitados() {
        for (v, e) in [
            (json!({}), 0),
            (json!({"segundos": 4}), 4),
            (json!({"segundos": 99}), 10),
            (json!({"segundos": -3}), 0),
            (json!({"segundos": "x"}), 0),
        ] {
            assert_eq!(screen_seconds(&v), e, "{v}");
        }
    }

    /// Ponta a ponta com o claude REAL e imagens sintéticas (a tela do usuário não é enviada). Requer
    /// `cargo build -p spark-mcp`. Rodar: `cargo test -p spark --lib -- --ignored --nocapture real_ver_tela`
    #[cfg(windows)]
    #[tokio::test]
    #[ignore]
    async fn real_ver_tela() {
        use crate::engine::{config::DEFAULT_SYSTEM_PROMPT, parser::Parsed, process};
        use base64::Engine as _;
        struct Cores;
        impl Ui for Cores {
            fn emit(&self, e: &'static str, _: serde_json::Value) {
                panic!("não devia perguntar: {e}");
            }
            fn show_overlay(&self, _: u64) {}
            fn voice_begin(&self, _: u64, _: u64, _: &str) {}
            fn voice_ended(&self, _: u64) {}
            fn client_belongs(&self, c: u32, r: u32) -> bool {
                is_descendant_os(c, r)
            }
            fn screen_frames(&self, s: u8) -> Result<Vec<Quadro>, String> {
                println!("ver_tela pediu {s} s");
                let cor = |rotulo: &str, rgb: [u8; 3]| {
                    let mut j = Vec::new();
                    jpeg_encoder::Encoder::new(&mut j, 80)
                        .encode(
                            &rgb.repeat(1568 * 882),
                            1568,
                            882,
                            jpeg_encoder::ColorType::Rgb,
                        )
                        .unwrap();
                    Quadro {
                        rotulo: rotulo.into(),
                        dados: base64::engine::general_purpose::STANDARD.encode(j),
                    }
                };
                let mut q = vec![cor("Tela agora:", [220, 20, 20])];
                if s > 0 {
                    q.insert(0, cor("Tela 4 s antes da pergunta:", [20, 180, 20]));
                }
                Ok(q)
            }
        }
        let hub = Hub::new(Arc::new(Cores), ConfirmMode::Auto);
        let pipe = new_pipe_name().unwrap();
        serve(&pipe, hub.clone()).unwrap();
        let exe =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/spark-mcp.exe");
        let cfg = std::env::temp_dir().join(format!("spark-visao-{}.json", std::process::id()));
        let env = json!({"SPARK_CONFIRM_PIPE": pipe, "SPARK_CONFIRM_TOKEN": T,
            "SPARK_CONFIRM_PID": std::process::id().to_string()});
        let mcp = json!({"mcpServers": {"spark": {"command": exe, "args": [], "env": env}}});
        std::fs::write(&cfg, mcp.to_string()).unwrap();
        let _cfg = process::TempFile(cfg.clone());
        let spec = process::SpawnSpec {
            claude: process::resolve_claude("claude").unwrap(),
            model: "haiku".into(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.into(),
            mcp_config: Some(cfg),
        };
        let mut w = process::spawn(&spec, 1).unwrap();
        let mut io = w.io.take().unwrap();
        for (turn, pergunta, esperado) in [
            (1, "Que cor está na minha tela?", "vermelh"),
            (
                2,
                "O que apareceu na tela uns 4 segundos atrás? Que cor era?",
                "verde",
            ),
        ] {
            let t0 = Instant::now();
            hub.begin_turn(turn, T, w.pid());
            io.send(pergunta).await.unwrap();
            let texto = loop {
                let ev = tokio::time::timeout(Duration::from_secs(45), io.rx.recv());
                match ev.await.expect("prazo").expect("claude encerrou") {
                    Parsed::ToolStart(n) => hub.observe_tool(T, &n),
                    Parsed::ToolCalls(cs) => {
                        for (n, i) in cs {
                            println!("  {n} {i}");
                            hub.observe_call(T, &n, &i, true);
                        }
                    }
                    Parsed::Result(r) => break r.text,
                    _ => {}
                }
            };
            hub.end_turn(turn);
            println!("[{:?}] {pergunta} -> {texto}", t0.elapsed());
            assert!(texto.to_lowercase().contains(esperado));
        }
        w.kill();
    }

    async fn espera_pendente(hub: &Hub) {
        while !hub.has_pending() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn sem_barreira_no_prazo_pergunta_e_nunca_aprova() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::with_timeouts(
            ui.clone(),
            ConfirmMode::Auto,
            Duration::from_millis(200),
            Duration::from_millis(60),
        );
        hub.begin_turn(1, T, Some(100));
        // nenhum tool_use observado
        let r = hub.handle(req(Acao::AbrirApp), CLIENT).await;
        assert_eq!(
            r,
            Response::denied(Motivo::Tempo),
            "perguntou e ninguém aprovou"
        );
        assert!(nomes(&ui).contains(&"spark://confirm"));
    }

    #[tokio::test]
    async fn consumidor_atrasado_ve_a_web_antes_de_decidir() {
        // O pedido chega ao pipe ANTES de o motor ler do stdout o WebFetch e o tool_use.
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::with_timeouts(
            ui.clone(),
            ConfirmMode::Auto,
            Duration::from_secs(5),
            Duration::from_secs(3),
        );
        hub.begin_turn(1, T, Some(100));
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirUrl), CLIENT).await });
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!hub.has_pending(), "ainda esperando a barreira");
        // o motor processa o stdout (ordem do stream: web, depois o tool_use da ação)
        hub.observe_tool(T, "WebSearch");
        credito_hub(&hub, Acao::AbrirUrl);
        espera_pendente(&hub).await;
        assert!(hub.deny_pending(Via::Usuario));
        assert_eq!(t.await.unwrap(), Response::denied(Motivo::Usuario));
    }

    #[tokio::test]
    async fn consumidor_atrasado_sem_web_aprova_depois_da_barreira() {
        let hub = Hub::new(Arc::new(FakeUi::default()), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
        tokio::time::sleep(Duration::from_millis(80)).await;
        credito_hub(&hub, Acao::AbrirApp);
        assert_eq!(t.await.unwrap(), Response::approved());
    }

    #[tokio::test]
    async fn pedido_atrasado_de_turno_anterior_nao_aproveita_barreira_velha() {
        let hub = Hub::with_timeouts(
            Arc::new(FakeUi::default()),
            ConfirmMode::Auto,
            Duration::from_millis(100),
            Duration::from_millis(50),
        );
        hub.begin_turn(1, T, Some(100));
        credito_hub(&hub, Acao::AbrirApp);
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), CLIENT).await,
            Response::approved()
        );
        // turno 2 do mesmo worker: um segundo pedido sem novo tool_use não passa direto
        hub.begin_turn(2, T, Some(100));
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), CLIENT).await,
            Response::denied(Motivo::Tempo)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dois_clientes_concorrentes_para_a_mesma_chamada_so_um_aprova() {
        for _ in 0..40 {
            let ui = Arc::new(FakeUi::default());
            let hub = Hub::with_timeouts(
                ui.clone(),
                ConfirmMode::Auto,
                Duration::from_millis(150),
                Duration::from_millis(60),
            );
            hub.begin_turn(1, T, Some(100));
            credito_hub(&hub, Acao::AbrirApp); // UM crédito para duas conexões
            let (h1, h2) = (hub.clone(), hub.clone());
            let a = tokio::spawn(async move { h1.handle(req(Acao::AbrirApp), CLIENT).await });
            let b = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
            let (a, b) = (a.await.unwrap(), b.await.unwrap());
            let aprovados = [&a, &b].iter().filter(|r| r.aprovado).count();
            assert_eq!(aprovados, 1, "{a:?} {b:?}");
        }
    }

    #[tokio::test]
    async fn cliente_que_nao_e_descendente_do_claude_e_negado() {
        struct Nega;
        impl Ui for Nega {
            fn emit(&self, _: &'static str, _: serde_json::Value) {}
            fn show_overlay(&self, _: u64) {}
            fn voice_begin(&self, _: u64, _: u64, _: &str) {}
            fn voice_ended(&self, _: u64) {}
            fn client_belongs(&self, c: u32, r: u32) -> bool {
                c == r + 1
            }
        }
        let hub = Hub::new(Arc::new(Nega), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        credito_hub(&hub, Acao::AbrirApp);
        // pid do cliente fora da árvore do claude (100), ausente, ou worker sem pid
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), Some(999)).await,
            Response::denied(Motivo::Invalido)
        );
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), None).await,
            Response::denied(Motivo::Invalido)
        );
        hub.begin_turn(2, T, None);
        credito_hub(&hub, Acao::AbrirApp);
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), Some(101)).await,
            Response::denied(Motivo::Invalido),
            "sem PID do claude não dá para provar a ascendência"
        );
        // dentro da árvore: segue o fluxo normal (o crédito não foi gasto pelas negadas)
        hub.begin_turn(3, T, Some(100));
        credito_hub(&hub, Acao::AbrirApp);
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), Some(101)).await,
            Response::approved()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolver_entre_emitir_e_iniciar_voz_nunca_deixa_voz_orfa() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Sempre);
        for _ in 0..150 {
            hub.begin_turn(1, T, Some(100));
            let h2 = hub.clone();
            let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
            // resolve o mais cedo possível (Esc) em outra thread
            let h3 = hub.clone();
            let esc = std::thread::spawn(move || {
                while !h3.deny_pending(Via::Usuario) {
                    std::thread::yield_now();
                }
            });
            esc.join().unwrap();
            assert_eq!(t.await.unwrap(), Response::denied(Motivo::Usuario));
        }
        let log = ui.voice.lock().unwrap().clone();
        assert_eq!(log.len(), 300);
        for par in log.chunks(2) {
            assert_eq!(par[0].0, "begin", "{log:?}");
            assert_eq!(par[1].0, "ended", "{log:?}");
            assert_eq!(par[0].1, par[1].1, "{log:?}");
        }
    }

    #[test]
    fn voz_so_inicia_com_id_pendente() {
        // A UI de voz é chamada sob o lock do Hub: no momento do `voice_begin` o id está pendente.
        struct Checa(Mutex<Option<Arc<Hub>>>, Mutex<Vec<bool>>);
        impl Ui for Checa {
            fn emit(&self, _: &'static str, _: serde_json::Value) {}
            fn show_overlay(&self, _: u64) {}
            fn voice_begin(&self, _id: u64, _t: u64, _titulo: &str) {
                // não pode tomar o lock do Hub aqui (já está travado): try_lock tem de falhar
                let hub = self.0.lock().unwrap().clone().unwrap();
                self.1.lock().unwrap().push(hub.state.try_lock().is_err());
            }
            fn voice_ended(&self, _id: u64) {}
            fn client_belongs(&self, _c: u32, _r: u32) -> bool {
                true
            }
        }
        let ui = Arc::new(Checa(Mutex::new(None), Mutex::new(vec![])));
        let hub = Hub::new(ui.clone(), ConfirmMode::Sempre);
        *ui.0.lock().unwrap() = Some(hub.clone());
        hub.begin_turn(1, T, Some(100));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let h2 = hub.clone();
            let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
            espera_pendente(&hub).await;
            hub.deny_pending(Via::Usuario);
            t.await.unwrap();
        });
        assert_eq!(*ui.1.lock().unwrap(), vec![true]);
    }

    #[tokio::test]
    async fn hub_pergunta_e_usuario_aprova() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        hub.observe_tool(T, "WebFetch");
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirUrl), CLIENT).await });
        while !hub.has_pending() {
            tokio::task::yield_now().await;
        }
        assert!(!hub.resolve(999, true, Via::Usuario), "id desconhecido");
        let id = {
            let ev = ui.events.lock().unwrap();
            let c = ev.iter().find(|e| e.0 == "spark://confirm").unwrap();
            assert_eq!(c.1["turn_id"], 1);
            assert_eq!(c.1["acao"], "abrir_url");
            assert_eq!(c.1["titulo"], "Abrir o site exemplo.com?");
            assert_eq!(c.1["expira_ms"], 30000);
            c.1["id"].as_u64().unwrap()
        };
        assert!(hub.resolve(id, true, Via::Usuario));
        assert_eq!(t.await.unwrap(), Response::approved());
        let ev = ui.events.lock().unwrap();
        let fim = ev.iter().find(|e| e.0 == "spark://confirm-end").unwrap();
        assert_eq!(fim.1["aprovado"], true);
        assert_eq!(fim.1["motivo"], "usuario");
        assert_eq!(
            *ui.voice.lock().unwrap(),
            vec![("begin", id), ("ended", id)]
        );
    }

    #[test]
    fn reenvio_leva_o_mesmo_id_e_o_prazo_restante() {
        let now = Instant::now();
        let mut s = st(T);
        let limite = Duration::from_secs(30);
        assert_eq!(s.card_to_resend(now, limite), None, "nada pendente");
        let (id, _rx) = s.open(1, now);
        s.set_card(id, json!({"id": id, "expira_ms": 30000}));
        let depois = |seg| now + Duration::from_secs(seg);
        let card = s.card_to_resend(depois(12), limite).unwrap();
        assert_eq!(
            (card["id"].as_u64(), card["expira_ms"].as_u64()),
            (Some(id), Some(18000))
        );
        assert_eq!(s.card_to_resend(depois(30), limite), None, "prazo esgotado");
        s.resolve(id, false, Via::Usuario, now);
        assert_eq!(s.card_to_resend(now, limite), None, "já resolvido");
    }

    #[tokio::test]
    async fn hub_reenvia_so_enquanto_pendente_e_nao_resolve_nada() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Sempre);
        hub.begin_turn(1, T, Some(100));
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
        while !nomes(&ui).contains(&"show") {
            tokio::task::yield_now().await;
        }
        hub.resend_pending();
        let cards: Vec<_> = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.0 == "spark://confirm")
            .map(|e| e.1.clone())
            .collect();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0]["id"], cards[1]["id"]);
        assert_eq!(cards[0]["titulo"], cards[1]["titulo"]);
        assert!(cards[1]["expira_ms"].as_u64().unwrap() <= 30000);
        assert!(hub.has_pending(), "reenviar não decide");
        assert!(hub.deny_pending(Via::Usuario));
        assert_eq!(t.await.unwrap(), Response::denied(Motivo::Usuario));
        let antes = ui.events.lock().unwrap().len();
        hub.resend_pending();
        assert_eq!(ui.events.lock().unwrap().len(), antes);
    }

    #[tokio::test]
    async fn hub_timeout_nega_com_tempo() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::with_timeouts(
            ui.clone(),
            ConfirmMode::Sempre,
            Duration::from_millis(80),
            BARRIER_TIMEOUT,
        );
        hub.begin_turn(1, T, Some(100));
        let r = hub.handle(req(Acao::DefinirVolume), CLIENT).await;
        assert_eq!(r, Response::denied(Motivo::Tempo));
        assert!(!hub.has_pending());
        let ev = ui.events.lock().unwrap();
        let fim = ev.iter().find(|e| e.0 == "spark://confirm-end").unwrap();
        assert_eq!(
            (fim.1["aprovado"].as_bool(), fim.1["motivo"].as_str()),
            (Some(false), Some("tempo"))
        );
    }

    #[tokio::test]
    async fn hub_cancelamento_e_esconder_overlay() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Sempre);
        hub.begin_turn(1, T, Some(100));
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
        while !hub.has_pending() {
            tokio::task::yield_now().await;
        }
        hub.cancel_all();
        assert_eq!(t.await.unwrap(), Response::denied(Motivo::Cancelado));
        // pedido sem turno
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), CLIENT).await,
            Response::denied(Motivo::SemTurno)
        );
        // esconder o overlay nega com "usuario"
        hub.begin_turn(2, T, Some(100));
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
        while !hub.has_pending() {
            tokio::task::yield_now().await;
        }
        assert!(hub.deny_pending(Via::Usuario));
        assert_eq!(t.await.unwrap(), Response::denied(Motivo::Usuario));
    }

    #[tokio::test]
    async fn hub_rejeita_texto_vazio_e_segundo_pedido() {
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Sempre);
        hub.begin_turn(1, T, Some(100));
        let mut r = req(Acao::AbrirApp);
        r.alvo = "\u{202E}\n".into();
        assert_eq!(
            hub.handle(r, CLIENT).await,
            Response::denied(Motivo::Invalido)
        );
        let h2 = hub.clone();
        let t = tokio::spawn(async move { h2.handle(req(Acao::AbrirApp), CLIENT).await });
        while !hub.has_pending() {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            hub.handle(req(Acao::AbrirApp), CLIENT).await,
            Response::denied(Motivo::Cancelado),
            "segundo pedido enquanto há pendente"
        );
        hub.deny_pending(Via::Cancelado);
        let _ = t.await;
    }

    // ── protocolo (sem pipe) ──

    async fn rodar(hub: &Hub, entrada: &[u8]) -> String {
        let (mut cliente, servidor) = tokio::io::duplex(1 << 16);
        cliente.write_all(entrada).await.unwrap();
        handle_conn(hub, servidor, Some(200)).await;
        let mut out = String::new();
        cliente.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn conn_linha_invalida_ou_grande_e_negada() {
        let hub = Hub::new(Arc::new(FakeUi::default()), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        let out = rodar(&hub, b"isso nao e json\n").await;
        assert_eq!(out, "{\"aprovado\":false,\"motivo\":\"invalido\"}\n");
        let mut grande = vec![b'a'; MAX_LINE * 2];
        grande.push(b'\n');
        let out = rodar(&hub, &grande).await;
        assert!(out.contains("invalido"), "{out}");
        credito_hub(&hub, Acao::DefinirVolume);
        let ok = format!(
            "{{\"token\":\"{T}\",\"acao\":\"definir_volume\",\"alvo\":\"volume 10%\",\"descricao\":\"Definir o volume para 10%?\",\"entrada\":{{\"nivel\":10}}}}\n"
        );
        assert_eq!(rodar(&hub, ok.as_bytes()).await, "{\"aprovado\":true}\n");
    }

    #[tokio::test]
    async fn conn_cliente_mudo_estoura_leitura() {
        let hub = Hub::new(Arc::new(FakeUi::default()), ConfirmMode::Auto);
        let (_cliente, servidor) = tokio::io::duplex(64);
        let r = tokio::time::timeout(
            Duration::from_secs(5),
            handle_conn(&hub, servidor, Some(200)),
        )
        .await;
        assert!(r.is_ok(), "a leitura precisa ter prazo (2 s)");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pipe_real_ponta_a_ponta() {
        use tokio::net::windows::named_pipe::ClientOptions;
        let ui = Arc::new(FakeUi::default());
        let hub = Hub::new(ui.clone(), ConfirmMode::Auto);
        hub.begin_turn(1, T, Some(100));
        let nome = new_pipe_name().unwrap();
        serve(&nome, hub.clone()).unwrap();
        // 2ª instância com o mesmo nome e FIRST_PIPE_INSTANCE falha (anti-squatting)
        assert!(
            tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&nome)
                .is_err()
        );

        async fn pedir(nome: &str, linha: String) -> String {
            let mut c = loop {
                match ClientOptions::new().open(nome) {
                    Ok(c) => break c,
                    Err(e) if e.raw_os_error() == Some(231) => {
                        tokio::time::sleep(Duration::from_millis(20)).await
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            c.write_all(linha.as_bytes()).await.unwrap();
            let mut r = BufReader::new(c);
            let mut out = String::new();
            r.read_line(&mut out).await.unwrap();
            out
        }
        let linha = |tok: &str, acao: &str| {
            format!(
                "{{\"token\":\"{tok}\",\"acao\":\"{acao}\",\"alvo\":\"x\",\"descricao\":\"Abrir x?\",\"entrada\":{{\"alvo\":\"x\"}}}}\n"
            )
        };
        // aprovado na hora (a barreira = tool_use já lido do stdout)
        credito_hub(&hub, Acao::AbrirApp);
        assert_eq!(
            pedir(&nome, linha(T, "abrir_app")).await,
            "{\"aprovado\":true}\n"
        );
        // token errado
        assert!(
            pedir(&nome, linha("ruim", "abrir_app"))
                .await
                .contains("sem_turno")
        );
        // com web na sessão: pergunta, e o "usuário" aprova; dois clientes ao mesmo tempo
        hub.observe_tool(T, "WebFetch");
        let n2 = nome.clone();
        let a = tokio::spawn(async move { pedir(&n2, linha(T, "abrir_url")).await });
        while !hub.has_pending() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let n3 = nome.clone();
        let b = tokio::spawn(async move { pedir(&n3, linha(T, "abrir_url")).await });
        // o segundo é negado enquanto o primeiro está pendente
        assert!(b.await.unwrap().contains("\"aprovado\":false"));
        let id = ui
            .events
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.0 == "spark://confirm")
            .unwrap()
            .1["id"]
            .as_u64()
            .unwrap();
        hub.resolve(id, true, Via::Usuario);
        assert_eq!(a.await.unwrap(), "{\"aprovado\":true}\n");
    }
}
