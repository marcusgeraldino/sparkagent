//! Controle de qual turno está "vigente". Lógica pura (sem Tauri) para poder ser testada:
//! depois de cancelado ou interrompido, nenhum evento do turno deve ser emitido.
//!
//! - **cancelar** (reset/promoção/shutdown): o processo será descartado; o turno some do slot.
//! - **interromper** (palavra de ativação): o processo e a conversa são mantidos; o turno continua
//!   registrado até o `result` do claude, mas fica *mudo* (`is_current` = falso).

use std::time::Instant;
use tokio::sync::watch;

struct Current {
    id: u64,
    cancel: watch::Sender<bool>,
    interrupt: watch::Sender<bool>,
    interrupted: bool,
    started: Instant,
    /// Texto já emitido (parcial) deste turno.
    partial: String,
}

/// Fim de um turno que não terminou normalmente (cancelado ou interrompido).
#[derive(Debug, PartialEq, Eq)]
pub struct TurnEnd {
    pub id: u64,
    pub interrupted: bool,
    pub partial: String,
    pub duration_ms: u64,
}

/// Receptores entregues ao executor do turno.
pub struct TurnSignals {
    pub cancel: watch::Receiver<bool>,
    pub interrupt: watch::Receiver<bool>,
}

#[derive(Default)]
pub struct TurnSlot {
    current: Option<Current>,
}

impl TurnSlot {
    /// Registra o turno vigente.
    pub fn begin(&mut self, turn_id: u64) -> TurnSignals {
        let (cancel, cancel_rx) = watch::channel(false);
        let (interrupt, interrupt_rx) = watch::channel(false);
        self.current = Some(Current {
            id: turn_id,
            cancel,
            interrupt,
            interrupted: false,
            started: Instant::now(),
            partial: String::new(),
        });
        TurnSignals {
            cancel: cancel_rx,
            interrupt: interrupt_rx,
        }
    }

    /// O turno pode emitir eventos? (vigente e não interrompido)
    pub fn is_current(&self, turn_id: u64) -> bool {
        matches!(&self.current, Some(c) if c.id == turn_id && !c.interrupted)
    }

    pub fn current_id(&self) -> Option<u64> {
        self.current.as_ref().map(|c| c.id)
    }

    pub fn is_interrupted(&self, turn_id: u64) -> bool {
        matches!(&self.current, Some(c) if c.id == turn_id && c.interrupted)
    }

    /// Pede a interrupção do turno vigente (uma única vez). `false` se não há turno ou já foi pedida.
    pub fn interrupt(&mut self) -> bool {
        match &mut self.current {
            Some(c) if !c.interrupted => {
                c.interrupted = true;
                let _ = c.interrupt.send(true);
                true
            }
            _ => false,
        }
    }

    /// Acumula o texto parcial emitido (só enquanto o turno pode emitir).
    pub fn push_partial(&mut self, turn_id: u64, text: &str) {
        if let Some(c) = &mut self.current
            && c.id == turn_id
            && !c.interrupted
        {
            c.partial.push_str(text);
        }
    }

    fn end_of(c: Current) -> TurnEnd {
        TurnEnd {
            id: c.id,
            interrupted: c.interrupted,
            partial: c.partial,
            duration_ms: c.started.elapsed().as_millis() as u64,
        }
    }

    /// Cancela o turno vigente (se houver), mesmo que interrompido.
    pub fn cancel(&mut self) -> Option<TurnEnd> {
        let c = self.current.take()?;
        let _ = c.cancel.send(true);
        Some(Self::end_of(c))
    }

    /// Encerra o turno (normal ou interrompido). `None` se ele já foi cancelado.
    pub fn finish(&mut self, turn_id: u64) -> Option<TurnEnd> {
        if matches!(&self.current, Some(c) if c.id == turn_id) {
            self.current.take().map(Self::end_of)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_stops_emission_and_signals() {
        let mut s = TurnSlot::default();
        let sig = s.begin(7);
        assert!(s.is_current(7));
        assert!(!*sig.cancel.borrow());
        assert_eq!(s.cancel().map(|e| e.id), Some(7));
        assert!(
            !s.is_current(7),
            "nenhum evento do turno 7 após o cancelamento"
        );
        assert!(*sig.cancel.borrow());
        assert!(s.finish(7).is_none());
        assert!(s.cancel().is_none());
    }

    #[test]
    fn finish_and_newer_turn() {
        let mut s = TurnSlot::default();
        let _ = s.begin(1);
        assert!(s.finish(1).is_some());
        let _ = s.begin(2);
        assert!(!s.is_current(1));
        assert!(s.finish(1).is_none());
        assert!(s.is_current(2));
    }

    #[test]
    fn interrupt_mutes_but_keeps_turn_registered() {
        let mut s = TurnSlot::default();
        let sig = s.begin(3);
        s.push_partial(3, "olá");
        assert!(s.interrupt());
        s.push_partial(3, " ignorado");
        assert!(!s.interrupt(), "só uma vez");
        assert!(*sig.interrupt.borrow());
        assert!(!*sig.cancel.borrow());
        assert!(!s.is_current(3), "nenhum evento depois da interrupção");
        assert!(s.is_interrupted(3));
        let end = s
            .finish(3)
            .expect("o executor ainda encerra o turno depois do result");
        assert!(end.interrupted);
        assert_eq!(
            end.partial, "olá",
            "o parcial anterior à interrupção vai no done terminal"
        );
        assert!(!s.interrupt());
    }

    #[test]
    fn cancel_after_interrupt_reports_interrupted_with_partial() {
        let mut s = TurnSlot::default();
        let sig = s.begin(4);
        s.push_partial(4, "meio");
        s.interrupt();
        let end = s.cancel().expect("turno registrado");
        assert_eq!(
            (end.id, end.interrupted, end.partial.as_str()),
            (4, true, "meio")
        );
        assert!(*sig.cancel.borrow());
        assert!(s.finish(4).is_none(), "o terminal só sai uma vez");
    }

    #[test]
    fn partial_only_for_current_turn() {
        let mut s = TurnSlot::default();
        s.begin(1);
        s.push_partial(2, "x");
        s.push_partial(1, "a");
        s.push_partial(1, "b");
        assert_eq!(s.cancel().unwrap().partial, "ab");
    }
}
