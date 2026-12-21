//! Carimbo de data/hora local prefixado em cada mensagem, para o modelo acertar datas, horários e fusos
//! sem precisar de ferramenta (o processo `claude` fica aberto por horas; o system prompt não serve para isso).

use chrono::{DateTime, Datelike, Local, Offset, TimeZone, Timelike};

const DIAS: [&str; 7] = [
    "segunda-feira",
    "terça-feira",
    "quarta-feira",
    "quinta-feira",
    "sexta-feira",
    "sábado",
    "domingo",
];

/// Ex.: `[agora: domingo, 20/12/2026 18:42, UTC-03:00]`
pub fn stamp<Tz: TimeZone>(now: &DateTime<Tz>) -> String {
    let secs = now.offset().fix().local_minus_utc();
    let sign = if secs < 0 { '-' } else { '+' };
    let (h, m) = (secs.unsigned_abs() / 3600, secs.unsigned_abs() % 3600 / 60);
    format!(
        "[agora: {}, {:02}/{:02}/{} {:02}:{:02}, UTC{sign}{h:02}:{m:02}]",
        DIAS[now.weekday().num_days_from_monday() as usize],
        now.day(),
        now.month(),
        now.year(),
        now.hour(),
        now.minute(),
    )
}

/// Mensagem do usuário com o carimbo da hora local atual.
pub fn with_clock(text: &str) -> String {
    format!("{} {text}", stamp(&Local::now()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn formata_brasilia() {
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let t = tz.with_ymd_and_hms(2026, 12, 20, 18, 42, 7).unwrap();
        assert_eq!(stamp(&t), "[agora: domingo, 20/12/2026 18:42, UTC-03:00]");
    }

    #[test]
    fn formata_offset_positivo_com_minutos() {
        let tz = FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap();
        let t = tz.with_ymd_and_hms(2027, 1, 4, 9, 5, 0).unwrap();
        assert_eq!(
            stamp(&t),
            "[agora: segunda-feira, 04/01/2027 09:05, UTC+05:30]"
        );
    }
}
