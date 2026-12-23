//! Decisões puras de segurança: para onde a leitura da web pode ir e quais caminhos são nossos.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

/// Página pública: `http(s)` cujo destino, como escrito, não é esta máquina nem a rede local. Um nome que o DNS
/// resolva para um IP local passa (risco conhecido). Na dúvida, não.
pub(super) fn is_public_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if let Some(v6) = host.strip_prefix('[') {
        let v6 = v6.split(']').next().unwrap_or_default();
        return v6.parse::<Ipv6Addr>().is_ok_and(public_v6);
    }
    let host = host.split(':').next().unwrap_or_default();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // `%xx` e letras fora do ASCII ainda seriam convertidos pelo cliente HTTP.
    if host.is_empty()
        || !host.is_ascii()
        || host.contains(|c: char| c == '%' || c.is_whitespace() || c.is_control())
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
    {
        return false;
    }
    match loose_v4(&host) {
        Some(ip) => public_v4(ip),
        None => true,
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.octets()[0] == 0)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4() {
        // Cobre `::1`, `::` e os mapeados (`::ffff:127.0.0.1`).
        return public_v4(v4);
    }
    let first = ip.segments()[0];
    first & 0xfe00 != 0xfc00 && first & 0xffc0 != 0xfe80
}

/// IPv4 nas formas que o cliente HTTP aceita: `127.1`, `2130706433`, `0x7f.0.0.1`, `0177.0.0.1`.
fn loose_v4(host: &str) -> Option<Ipv4Addr> {
    let parts: Vec<u64> = host
        .split('.')
        .map(|p| {
            if let Some(hex) = p.strip_prefix("0x") {
                u64::from_str_radix(hex, 16).ok()
            } else if p.len() > 1 && p.starts_with('0') {
                u64::from_str_radix(&p[1..], 8).ok()
            } else {
                p.parse().ok()
            }
        })
        .collect::<Option<_>>()?;
    let (last, head) = parts.split_last()?;
    if head.len() > 3 || head.iter().any(|&p| p > 255) {
        return None;
    }
    let tail_bits = 8 * (4 - head.len() as u32);
    if *last >= 1u64 << tail_bits {
        return None;
    }
    let high = head
        .iter()
        .enumerate()
        .fold(0u64, |acc, (i, &p)| acc | p << (24 - 8 * i));
    Some(Ipv4Addr::from((high | last) as u32))
}

/// Regras `webfetch` do OpenCode (vale a última que casa; `*` vem primeiro porque as chaves são ordenadas).
/// Cobre os destinos locais literais; o OpenCode compara sem diferenciar maiúsculas no Windows.
pub(super) fn webfetch_rules() -> serde_json::Value {
    let mut hosts: Vec<String> = [
        "localhost*",
        "0*",
        "127.*",
        "10.*",
        "192.168.*",
        "169.254.*",
    ]
    .map(String::from)
    .into();
    hosts.extend((16..=31).map(|n| format!("172.{n}.*")));
    hosts.extend(["[::*", "[0*", "[f*"].map(String::from));
    let mut rules = serde_json::Map::new();
    rules.insert("*".into(), "allow".into());
    let mut deny = |p: String| {
        rules.insert(p, "deny".into());
    };
    for h in &hosts {
        deny(format!("*://{h}"));
        deny(format!("*://*@{h}"));
    }
    for end in ["", "/*", ":*", ".", "./*"] {
        deny(format!("*://*.local{end}"));
        deny(format!("*://*.localhost{end}"));
    }
    // Barras a mais e host escapado mudam o que a regra enxerga.
    deny("*:///*".into());
    deny("*://%*".into());
    rules.into()
}

/// Componentes de um caminho absoluto local, sem tocar no disco. UNC, `\\?\`, relativo, `.` e `..` = `None`.
fn parts(path: &str) -> Option<Vec<String>> {
    let path = if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    };
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let absolute = if cfg!(windows) {
        let b = path.as_bytes();
        b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
    } else {
        path.starts_with('/') && !path.starts_with("//")
    };
    if !absolute {
        return None;
    }
    path.split(sep)
        .filter(|p| !p.is_empty())
        .map(|p| {
            // O Windows ignora ponto e espaço no fim: `.. ` seria `..`.
            let odd = p.ends_with(['.', ' ']) || p.chars().any(char::is_control);
            (!odd).then(|| {
                if cfg!(windows) {
                    p.to_lowercase()
                } else {
                    p.to_owned()
                }
            })
        })
        .collect()
}

/// O que sobra de `path` depois de `root`, comparando só o texto.
fn below(path: &str, root: &Path) -> Option<Vec<String>> {
    let (path, root) = (parts(path)?, parts(root.to_str()?)?);
    path.strip_prefix(root.as_slice()).map(<[String]>::to_vec)
}

pub(super) fn is_inside(path: &str, root: &Path) -> bool {
    below(path, root).is_some_and(|rest| !rest.is_empty())
}

/// `<raiz>/<ferramenta conhecida>.json`, ou o `instructions.md` que o Antigravity grava ali com as instruções do
/// próprio `spark-mcp` e às vezes lê antes de chamar (negar encerra o turno calado).
pub(super) fn is_schema_file(path: &str, root: &Path, tools: &[&str]) -> bool {
    below(path, root).is_some_and(|rest| {
        let [file] = &rest[..] else {
            return false;
        };
        let file = file.to_ascii_lowercase();
        file == "instructions.md"
            || file
                .strip_suffix(".json")
                .is_some_and(|tool| tools.contains(&tool))
    })
}
