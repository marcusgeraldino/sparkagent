//! Preparação de texto para fala: divisão em frases em streaming e limpeza de Markdown.

/// Abreviações (minúsculas, sem ponto) após as quais um ponto NÃO encerra a frase.
const ABBREVIATIONS: &[&str] = &[
    "sr", "sra", "srta", "srs", "sras", "dr", "dra", "drs", "dras", "prof", "profa", "profs",
    "exmo", "exma", "av", "pág", "pag", "págs", "pags", "vs", "ex", "obs", "tel", "cel", "ltda",
    "eng", "arq", "min", "máx", "máx", "cap", "art", "fig", "ed", "vol", "núm", "num", "apt",
    "est", "mr", "mrs", "ms", "st", "jr", "no", "nº",
];

/// Acima deste tamanho (em caracteres) sem pontuação, corta em vírgula/espaço para não atrasar a fala.
const MAX_SENTENCE_CHARS: usize = 240;

/// Acumula pedaços de texto (streaming) e entrega frases completas e já limpas para o TTS.
#[derive(Debug, Default)]
pub struct SpeechBuffer {
    buf: String,
    /// Até duas crases do fim do último chunk (podem completar um ``` no próximo).
    carry: String,
    in_fence: bool,
}

impl SpeechBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Descarta tudo o que estiver acumulado.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.carry.clear();
        self.in_fence = false;
    }

    /// Adiciona um pedaço de texto; devolve as frases que ficaram completas.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        self.append_without_code(chunk);
        self.extract(false)
    }

    /// Fim da resposta: devolve o que sobrou (mesmo sem pontuação final).
    pub fn finish(&mut self) -> Vec<String> {
        if !self.in_fence {
            let c = std::mem::take(&mut self.carry);
            self.buf.push_str(&c);
        }
        let out = self.extract(true);
        self.clear();
        out
    }

    /// Acrescenta `chunk` ao buffer descartando blocos de código cercados por ``` (não são falados).
    fn append_without_code(&mut self, chunk: &str) {
        // Crases no fim do chunk anterior podem ser o começo de um ``` partido entre chunks.
        let joined = format!("{}{}", std::mem::take(&mut self.carry), chunk);
        let mut rest: &str = &joined;
        while !rest.is_empty() {
            match rest.find("```") {
                Some(pos) => {
                    if !self.in_fence {
                        self.buf.push_str(&rest[..pos]);
                    }
                    self.in_fence = !self.in_fence;
                    rest = &rest[pos + 3..];
                    if !self.in_fence {
                        self.buf.push('\n'); // fim do bloco: separa do que vem depois
                    }
                }
                None => {
                    let ticks = rest.chars().rev().take_while(|c| *c == '`').count().min(2);
                    let (body, tail) = rest.split_at(rest.len() - ticks);
                    if !self.in_fence {
                        self.buf.push_str(body);
                    }
                    self.carry.push_str(tail);
                    break;
                }
            }
        }
    }

    fn extract(&mut self, last: bool) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let cut = if last && !self.in_fence {
                find_boundary(&self.buf, true).or(if self.buf.trim().is_empty() {
                    None
                } else {
                    Some(self.buf.len())
                })
            } else {
                find_boundary(&self.buf, false)
            };
            let Some(end) = cut else { break };
            let sentence: String = self.buf.drain(..end).collect();
            let cleaned = clean_markdown(&sentence);
            if cleaned.chars().filter(|c| c.is_alphanumeric()).count() >= 2 {
                out.push(cleaned);
            }
            if self.buf.is_empty() {
                break;
            }
        }
        out
    }
}

/// Procura o fim (exclusivo, em bytes) da primeira frase completa em `s`.
fn find_boundary(s: &str, last: bool) -> Option<usize> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let (pos, c) = chars[i];
        if c == '\n' {
            return Some(pos + 1);
        }
        if is_terminator(c) {
            // consome a sequência de terminadores e fechamentos ("?!", "...", ".)", '."')
            let mut j = i;
            while j < n && (is_terminator(chars[j].1) || is_closer(chars[j].1)) {
                j += 1;
            }
            let run_end_pos = if j < n { chars[j].0 } else { s.len() };
            if j >= n {
                if last {
                    return Some(run_end_pos);
                }
                return None; // pode continuar no próximo chunk ("3." + "5")
            }
            if chars[j].1.is_whitespace() {
                if boundary_ok(s, &chars, i, j, last) {
                    return Some(run_end_pos);
                }
                if boundary_ok_pending(&chars, j) && !last {
                    return None;
                }
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    // Sem pontuação: fatia textos longos demais.
    if n > MAX_SENTENCE_CHARS {
        let window = &chars[..MAX_SENTENCE_CHARS];
        let cut = window
            .iter()
            .rposition(|(_, c)| *c == ',')
            .or_else(|| window.iter().rposition(|(_, c)| c.is_whitespace()))?;
        return Some(chars[cut].0 + chars[cut].1.len_utf8());
    }
    None
}

/// Decide se a pontuação `chars[i..j]` seguida de espaço em `chars[j]` encerra a frase.
fn boundary_ok(_s: &str, chars: &[(usize, char)], i: usize, j: usize, last: bool) -> bool {
    let first = chars[i].1;
    let run_is_single_period = first == '.' && j - i == 1;
    if !run_is_single_period {
        // "!", "?", ":", ";" e reticências: sempre encerram (já exigimos espaço depois)
        // exceto ":" entre números ("12: 30" é raro; ignorado).
        return true;
    }
    // Palavra imediatamente antes do ponto.
    let mut k = i;
    let mut word = String::new();
    while k > 0
        && (chars[k - 1].1.is_alphabetic() || chars[k - 1].1 == 'º' || chars[k - 1].1 == 'ª')
    {
        word.insert(0, chars[k - 1].1);
        k -= 1;
    }
    let lower = word.to_lowercase();
    if ABBREVIATIONS.contains(&lower.as_str()) {
        return false;
    }
    // Inicial de nome ("J. Silva"): uma única letra maiúscula.
    if word.chars().count() == 1 && word.chars().next().is_some_and(|c| c.is_uppercase()) {
        return false;
    }
    // Próximo caractere não-espaço em minúscula => continuação ("etc. e tal").
    let next = chars[j..]
        .iter()
        .map(|(_, c)| *c)
        .find(|c| !c.is_whitespace());
    match next {
        Some(c) => !c.is_lowercase(),
        None => last, // só espaços até o fim: espere mais texto, a menos que seja o fim
    }
}

/// Quando depois do espaço ainda não há texto suficiente para decidir, aguardar.
fn boundary_ok_pending(chars: &[(usize, char)], j: usize) -> bool {
    chars[j..].iter().all(|(_, c)| c.is_whitespace())
}

fn is_terminator(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | ':' | ';' | '…')
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '"' | '\'' | '”' | '’' | '»' | '*' | '_')
}

/// Remove marcação Markdown simples para a fala soar natural.
pub fn clean_markdown(s: &str) -> String {
    let mut text = String::with_capacity(s.len());
    for line in s.split('\n') {
        let l = line.trim_start();
        // títulos "### x"
        let l = if l.starts_with('#') {
            l.trim_start_matches('#').trim_start()
        } else {
            l
        };
        // citações "> x"
        let l = l.strip_prefix('>').map_or(l, str::trim_start);
        // marcadores de lista: "- x", "* x", "+ x", "• x", "1. x", "2) x"
        let l = strip_list_marker(l);
        text.push_str(l);
        text.push(' ');
    }
    let text = strip_links(&text);
    let text = replace_bare_urls(&text);
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '*' | '`' | '~' | '|' | '#' => {}
            // sublinhado de ênfase: remove; dentro de palavras (snake_case) vira espaço
            '_' => {
                let inside = i > 0
                    && i + 1 < chars.len()
                    && chars[i - 1].is_alphanumeric()
                    && chars[i + 1].is_alphanumeric();
                if inside {
                    out.push(' ');
                }
            }
            c if is_emoji(c) => {}
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_list_marker(l: &str) -> &str {
    let mut it = l.chars();
    match it.next() {
        Some('-' | '*' | '+' | '•') if l.chars().nth(1).is_some_and(char::is_whitespace) => {
            l[l.char_indices().nth(1).map_or(l.len(), |x| x.0)..].trim_start()
        }
        Some(d) if d.is_ascii_digit() => {
            let digits = l.chars().take_while(char::is_ascii_digit).count();
            let rest = &l[digits..];
            let mut r = rest.chars();
            match (r.next(), r.next()) {
                (Some('.' | ')'), Some(w)) if w.is_whitespace() => rest[1..].trim_start(),
                _ => l,
            }
        }
        _ => l,
    }
}

/// `[texto](url)` -> `texto`; `![alt](url)` -> `alt`.
fn strip_links(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            let close = chars[i + 1..]
                .iter()
                .position(|c| *c == ']')
                .map(|p| i + 1 + p);
            let link = close
                .filter(|c| chars.get(c + 1) == Some(&'('))
                .and_then(|c| {
                    chars[c + 2..]
                        .iter()
                        .position(|ch| *ch == ')')
                        .map(|p| (c, c + 2 + p))
                });
            if let Some((close, paren)) = link {
                out.extend(&chars[i + 1..close]);
                i = paren + 1;
                continue;
            }
        }
        if chars[i] == '!' && chars.get(i + 1) == Some(&'[') {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn replace_bare_urls(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let lw = w.to_lowercase();
            if lw.starts_with("http://") || lw.starts_with("https://") || lw.starts_with("www.") {
                // preserva pontuação final
                let tail: String = w
                    .chars()
                    .rev()
                    .take_while(|c| ".,;:!?)".contains(*c))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                format!("link{tail}")
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_emoji(c: char) -> bool {
    let u = c as u32;
    (0x1F000..=0x1FFFF).contains(&u)
        || (0x2600..=0x27BF).contains(&u)
        || (0xFE00..=0xFE0F).contains(&u)
        || u == 0x200D
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&str]) -> Vec<String> {
        let mut b = SpeechBuffer::new();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(b.push(c));
        }
        out.extend(b.finish());
        out
    }

    #[test]
    fn splits_basic_sentences() {
        assert_eq!(
            run(&["Olá! Tudo bem? Abrindo a calculadora. Pronto"]),
            vec!["Olá!", "Tudo bem?", "Abrindo a calculadora.", "Pronto"]
        );
    }

    #[test]
    fn streaming_chunks_and_decimals() {
        assert_eq!(
            run(&["O valor é 3", ".", "5 reais. Fim", "."]),
            vec!["O valor é 3.5 reais.", "Fim."]
        );
        assert_eq!(
            run(&["A versão 3.5 saiu. Ok."]),
            vec!["A versão 3.5 saiu.", "Ok."]
        );
    }

    #[test]
    fn abbreviations_and_initials() {
        assert_eq!(
            run(&["O Sr. Silva chegou. Depois saiu."]),
            vec!["O Sr. Silva chegou.", "Depois saiu."]
        );
        assert_eq!(
            run(&["Falei com a Dra. Ana e com J. Pereira."]),
            vec!["Falei com a Dra. Ana e com J. Pereira."]
        );
    }

    #[test]
    fn urls_do_not_split() {
        let r = run(&["Veja https://exemplo.com/a.b?x=1 agora. Sim."]);
        assert_eq!(r, vec!["Veja link agora.", "Sim."]);
        assert_eq!(
            run(&["Abra www.site.com.br. Depois"]),
            vec!["Abra link.", "Depois"]
        );
    }

    #[test]
    fn time_colon_and_newlines() {
        assert_eq!(run(&["São 12:30 agora."]), vec!["São 12:30 agora."]);
        assert_eq!(
            run(&["Itens:\n- um\n- dois\n"]),
            vec!["Itens:", "um", "dois"]
        );
    }

    #[test]
    fn waits_for_continuation_after_period() {
        let mut b = SpeechBuffer::new();
        assert!(b.push("Pronto.").is_empty()); // pode virar "Pronto.5"
        assert_eq!(b.push(" Próxima"), vec!["Pronto."]);
        assert_eq!(b.finish(), vec!["Próxima"]);
    }

    #[test]
    fn markdown_is_cleaned() {
        assert_eq!(
            run(&["## Título\n**Negrito** e `código` com [link](http://x.com/y)."]),
            vec!["Título", "Negrito e código com link."]
        );
        assert_eq!(clean_markdown("1. Primeiro item"), "Primeiro item");
        assert_eq!(
            clean_markdown("snake_case e _ênfase_"),
            "snake case e ênfase"
        );
        assert_eq!(clean_markdown("Feito ✅ 🎉"), "Feito");
    }

    #[test]
    fn code_fences_are_skipped() {
        assert_eq!(
            run(&["Veja:\n```rust\nfn main() {}\n```\nPronto."]),
            vec!["Veja:", "Pronto."]
        );
        assert_eq!(
            run(&["Veja `", "``\nx.y\n``", "`\nOk."]),
            vec!["Veja", "Ok."]
        );
    }

    #[test]
    fn long_text_without_punctuation_is_cut() {
        let long = "palavra ".repeat(60);
        let r = run(&[&long]);
        assert!(r.len() >= 2);
        assert!(r.iter().all(|s| s.chars().count() <= MAX_SENTENCE_CHARS));
    }

    #[test]
    fn ellipsis_and_quotes() {
        assert_eq!(
            run(&["Bem... certo. Ele disse \"ok!\" e saiu."]),
            vec!["Bem...", "certo.", "Ele disse \"ok!\"", "e saiu."]
        );
    }
}
