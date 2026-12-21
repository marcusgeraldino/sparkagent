//! Reproduz o cenário do bug RPC_E_CHANGED_MODE: UMA thread faz consultas (default_id, listagem) e tentativas de
//! abrir a saída enquanto o monitor dorme; o monitor é acordado e a MESMA thread abre a saída (padrão e por id)
//! e a entrada. Uso: cargo run -p spark-voice --release --example com_mode -- [--sleep]
use spark_voice::{audio_devices, default_id, diag, display};
use std::time::{Duration, Instant};

fn main() {
    let sleep = std::env::args().any(|a| a == "--sleep");
    if sleep && !audio_devices().outputs.is_empty() {
        display::turn_monitors_off();
        let t = Instant::now();
        while !audio_devices().outputs.is_empty() && t.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    if std::env::args().any(|a| a.starts_with("--mic")) {
        std::thread::spawn(|| {
            if std::env::args().any(|a| a == "--micid") {
                let id = audio_devices().inputs[0].id.clone();
                let _ = diag::capture_probe(Some(&id), 30_000);
            } else if std::env::args().any(|a| a == "--miclist") {
                let _ = audio_devices();
                std::thread::sleep(Duration::from_secs(30));
            } else {
                let _ = diag::capture_probe(None, 30_000);
            }
        });
        std::thread::sleep(Duration::from_millis(500));
    }
    let pre = std::env::args().find(|a| a == "--mta" || a == "--sta");
    let worker = std::thread::spawn(move || {
        // simula outra biblioteca que inicializou COM nesta thread antes do cpal
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Com::{
                COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx,
            };
            match pre.as_deref() {
                Some("--mta") => println!(
                    "pré-init MTA: {:?}",
                    CoInitializeEx(None, COINIT_MULTITHREADED)
                ),
                Some("--sta") => println!(
                    "pré-init STA: {:?}",
                    CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                ),
                _ => {}
            }
        }
        println!("saídas no início: {}", audio_devices().outputs.len());
        println!(
            "default_id(saída)={:?} default_id(entrada)={:?}",
            default_id(false),
            default_id(true)
        );
        println!(
            "tentativa sem saída: {:?}",
            diag::play_tone(None, 50).map(|r| r.name)
        );
        // acorda o monitor (como o Spark) a partir de OUTRA thread
        let waker = std::thread::spawn(|| {
            display::keep_display_awake(true);
            display::nudge_input();
            std::thread::sleep(Duration::from_secs(12));
            display::keep_display_awake(false);
        });
        let t = Instant::now();
        let mut ok = false;
        while t.elapsed() < Duration::from_secs(8) {
            match diag::play_tone(None, 300) {
                Ok(r) => {
                    println!(
                        "[{} ms] padrão: {} -> {} quadros OK",
                        t.elapsed().as_millis(),
                        r.name,
                        r.frames
                    );
                    ok = true;
                    break;
                }
                Err(e) => println!("[{} ms] padrão: ERRO {e}", t.elapsed().as_millis()),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("default_id(saída) depois: {:?}", default_id(false));
        for o in audio_devices().outputs {
            let r = diag::play_tone(Some(&o.id), 300);
            println!("por id {}: {:?}", o.label, r.map(|r| (r.frames, r.broken)));
        }
        for i in audio_devices().inputs {
            let r = diag::capture_probe(Some(&i.id), 300);
            println!(
                "entrada por id {}: {:?}",
                i.label,
                r.map(|r| (r.frames, r.broken))
            );
        }
        println!(
            "entrada padrão: {:?}",
            diag::capture_probe(None, 300).map(|r| r.frames)
        );
        let _ = waker.join();
        ok
    });
    println!(
        "resultado: {}",
        if worker.join().unwrap() {
            "OK"
        } else {
            "FALHOU"
        }
    );
}
