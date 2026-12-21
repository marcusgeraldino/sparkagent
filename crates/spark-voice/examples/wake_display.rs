//! Acorda a tela e mede quantos ms o endpoint de saída leva para aparecer.
//! Uso: cargo run -p spark-voice --release --example wake_display -- [es|input|both] [--sleep]
//!   es    = só SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED)
//!   input = só SendInput (movimento nulo)
//!   both  = os dois (padrão; é o que o Spark faz)
//!   --sleep = antes, apaga os monitores (SC_MONITORPOWER) e espera a saída sumir (só se houver saída).
use spark_voice::{audio_devices, display};
use std::time::{Duration, Instant};

fn outputs() -> usize {
    audio_devices().outputs.len()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let method = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map_or("both", String::as_str);
    let sleep = args.iter().any(|a| a == "--sleep");

    println!("saídas agora: {}", outputs());
    if sleep && outputs() > 0 {
        println!("apagando os monitores…");
        let t = Instant::now();
        display::turn_monitors_off();
        while outputs() > 0 && t.elapsed() < Duration::from_secs(40) {
            std::thread::sleep(Duration::from_millis(250));
        }
        println!(
            "saídas após {:.1} s: {}",
            t.elapsed().as_secs_f32(),
            outputs()
        );
    }
    let before = outputs();
    if before > 0 {
        println!("já há saída: nada a medir (use --sleep para apagar antes).");
    }

    let t0 = Instant::now();
    // a thread que segura a tela precisa viver enquanto medimos
    let holder = (method != "input").then(|| {
        std::thread::spawn(|| {
            display::keep_display_awake(true);
            std::thread::sleep(Duration::from_secs(25));
            display::keep_display_awake(false);
        })
    });
    if method != "es" {
        println!("SendInput aceito: {}", display::nudge_input());
    }
    let mut first = None;
    while t0.elapsed() < Duration::from_secs(20) {
        let n = outputs();
        if n > 0 {
            first = Some(t0.elapsed());
            println!(
                "endpoint de saída apareceu após {} ms ({n} saída(s))",
                first.unwrap().as_millis()
            );
            for o in audio_devices().outputs {
                println!(
                    "   {}{} [{}]",
                    if o.is_default { "* " } else { "  " },
                    o.label,
                    o.id
                );
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if first.is_none() {
        println!("NENHUMA saída em 20 s com o método '{method}'");
    }
    drop(holder);
    display::keep_display_awake(false);
}
