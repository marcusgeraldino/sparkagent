//! Testes com hardware real (não rodam por padrão): `cargo test -p spark-voice --test devices -- --ignored --nocapture`.

use spark_voice::{audio_devices, diag};

#[test]
#[ignore = "usa os dispositivos de áudio reais da máquina"]
fn every_listed_device_opens_by_id_and_consumes_samples() {
    let d = audio_devices();
    println!("{d:#?}");
    // ids únicos e rótulos únicos
    for list in [&d.outputs, &d.inputs] {
        let mut ids: Vec<_> = list.iter().map(|x| x.id.clone()).collect();
        let mut labels: Vec<_> = list.iter().map(|x| x.label.clone()).collect();
        ids.sort();
        ids.dedup();
        labels.sort();
        labels.dedup();
        assert_eq!(ids.len(), list.len(), "ids repetidos");
        assert_eq!(labels.len(), list.len(), "rótulos repetidos");
        assert!(list.iter().filter(|x| x.is_default).count() <= 1);
    }
    for x in &d.outputs {
        let r = diag::play_tone(Some(&x.id), 400).unwrap_or_else(|e| panic!("{}: {e}", x.label));
        assert_eq!(r.id, x.id);
        assert!(r.frames > 0 && !r.broken, "{}: {r:?}", x.label);
    }
    for x in &d.inputs {
        let r =
            diag::capture_probe(Some(&x.id), 400).unwrap_or_else(|e| panic!("{}: {e}", x.label));
        assert_eq!(r.id, x.id);
        assert!(r.frames > 0 && !r.broken, "{}: {r:?}", x.label);
    }
}

/// Regressão do `RPC_E_CHANGED_MODE` (0x80010106): com o microfone aberto no padrão, abrir a saída no
/// padrão, em outra thread que antes fez consultas, falhava ao acordar o monitor. Precisa de uma saída
/// ativa (acorde o monitor) e do microfone.
#[test]
#[ignore = "usa os dispositivos de áudio reais; precisa de saída e entrada ativas"]
fn default_output_opens_while_default_input_is_open_in_another_thread() {
    use std::time::Duration;
    if audio_devices().outputs.is_empty() || audio_devices().inputs.is_empty() {
        eprintln!("sem saída ou entrada ativa: nada a verificar");
        return;
    }
    let mic = std::thread::spawn(|| diag::capture_probe(None, 3000));
    std::thread::sleep(Duration::from_millis(500));
    let out = std::thread::spawn(|| {
        let _ = spark_voice::default_id(false); // consultas antes de abrir, na mesma thread
        let _ = audio_devices();
        let by_default = diag::play_tone(None, 300);
        let by_id = spark_voice::default_id(false)
            .map(|id| diag::play_tone(Some(&id), 300))
            .unwrap();
        (by_default, by_id)
    })
    .join()
    .unwrap();
    let (a, b) = out;
    assert!(a.as_ref().is_ok_and(|r| r.frames > 0), "padrão: {a:?}");
    assert!(b.as_ref().is_ok_and(|r| r.frames > 0), "por id: {b:?}");
    assert!(mic.join().unwrap().is_ok_and(|r| r.frames > 0));
}
