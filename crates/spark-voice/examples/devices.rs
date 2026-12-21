//! Lista os dispositivos de áudio (id, rótulo, padrão), mede o custo de conferir o padrão e toca um tom
//! curto e baixo em cada saída, por id, confirmando que o callback consome amostras.
//! Uso: cargo run -p spark-voice --release --example devices [-- --no-tone]
use spark_voice::{audio_devices, default_id, diag};
use std::time::Instant;

fn main() {
    let no_tone = std::env::args().any(|a| a == "--no-tone");
    let d = audio_devices();
    for (title, list) in [("SAÍDAS", &d.outputs), ("ENTRADAS", &d.inputs)] {
        println!("== {title} ({})", list.len());
        for x in list {
            println!(
                "  {} {}\n      id: {}",
                if x.is_default { "*" } else { " " },
                x.label,
                x.id
            );
        }
    }
    #[cfg(windows)]
    communications();

    // custo de conferir o padrão (o que o motor faz a cada ~3 s ocioso e antes de cada resposta)
    let t = Instant::now();
    let n = 200;
    for _ in 0..n {
        let _ = default_id(false);
        let _ = default_id(true);
    }
    println!(
        "custo de default_id(saída)+default_id(entrada): {:.3} ms por par ({n} repetições)",
        t.elapsed().as_secs_f64() * 1000.0 / n as f64
    );
    let t = Instant::now();
    let _ = audio_devices();
    println!(
        "custo de audio_devices() completo: {:.1} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );

    if no_tone {
        return;
    }
    println!("== captura de 600 ms em cada entrada, aberta por id");
    for x in &d.inputs {
        match diag::capture_probe(Some(&x.id), 600) {
            Ok(r) => println!(
                "  {:<55} {} Hz, {} amostras em {} blocos, quebrado={} -> {}",
                x.label,
                r.rate,
                r.frames,
                r.callbacks,
                r.broken,
                if r.frames > 0 && r.id == x.id {
                    "OK"
                } else {
                    "FALHOU"
                }
            ),
            Err(e) => println!("  {:<55} ERRO: {e}", x.label),
        }
    }
    println!("== tom de 440 Hz (baixo) por 600 ms em cada saída, aberta por id");
    for x in &d.outputs {
        match diag::play_tone(Some(&x.id), 600) {
            Ok(r) => println!(
                "  {:<55} {} Hz, {} quadros em {} callbacks, quebrado={} -> {}",
                x.label,
                r.rate,
                r.frames,
                r.callbacks,
                r.broken,
                if r.frames > 0 && r.id == x.id {
                    "OK"
                } else {
                    "FALHOU"
                }
            ),
            Err(e) => println!("  {:<55} ERRO: {e}", x.label),
        }
    }
    match diag::play_tone(None, 600) {
        Ok(r) => println!("  (padrão do Windows) {} -> {} quadros", r.name, r.frames),
        Err(e) => println!("  (padrão do Windows) ERRO: {e}"),
    }
    // id inexistente cai no padrão
    match diag::play_tone(Some("wasapi:{0.0.0.00000000}.{inexistente}"), 200) {
        Ok(r) => println!("  id inexistente -> abriu '{}' (padrão)", r.name),
        Err(e) => println!("  id inexistente -> ERRO: {e}"),
    }
}

/// Padrão por papel: "comunicação" pode ser outro dispositivo que o de "console/multimídia".
#[cfg(windows)]
fn communications() {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(e) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return;
        };
        println!("== padrão por papel (saída)");
        for (name, role) in [
            ("console", eConsole),
            ("multimídia", eMultimedia),
            ("comunicação", eCommunications),
        ] {
            let id = e
                .GetDefaultAudioEndpoint(eRender, role)
                .and_then(|d| d.GetId())
                .map(|p| p.to_string().unwrap_or_default())
                .unwrap_or_else(|e| format!("(erro {e})"));
            println!("  {name:<12} {id}");
        }
        println!("== padrão por papel (entrada)");
        for (name, role) in [
            ("console", eConsole),
            ("multimídia", eMultimedia),
            ("comunicação", eCommunications),
        ] {
            let id = e
                .GetDefaultAudioEndpoint(eCapture, role)
                .and_then(|d| d.GetId())
                .map(|p| p.to_string().unwrap_or_default())
                .unwrap_or_else(|e| format!("(erro {e})"));
            println!("  {name:<12} {id}");
        }
    }
}
