//! Entrada e saída de áudio com `cpal` (WASAPI no Windows).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::devices::{device_id, device_name};
use crate::ring::Ring;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    Device, Error, ErrorKind, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
};

/// Fluxo aberto + metadados. Soltar encerra o dispositivo.
pub struct Open {
    _stream: Stream,
    pub rate: u32,
    /// Rótulo do dispositivo (nome do sistema).
    pub name: String,
    /// Id do endpoint realmente aberto.
    pub id: String,
    /// Foi pedido um dispositivo que não existe mais: abriu o padrão.
    pub fell_back: bool,
    /// O sistema religou o fluxo a outra rota (mudou o padrão): reabrir.
    pub route_changed: Arc<AtomicBool>,
    /// Vira `true` quando o dispositivo some/invalida (desconexão, troca de formato...).
    pub broken: Arc<AtomicBool>,
    /// Encerra a thread que repassa o áudio de entrada.
    pump_stop: Arc<AtomicBool>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.pump_stop.store(true, Ordering::SeqCst);
    }
}

/// Procura o dispositivo: id exato primeiro; depois (compatibilidade) trecho do nome. Devolve também se
/// precisou cair no padrão porque o pedido não existe.
fn find_device(input: bool, wanted: Option<&str>) -> Option<(Device, bool)> {
    let host = cpal::default_host();
    let mut fell_back = false;
    if let Some(w) = wanted.map(str::trim).filter(|w| !w.is_empty()) {
        let list: Vec<Device> = if input {
            host.input_devices()
                .map(|d| d.collect())
                .unwrap_or_default()
        } else {
            host.output_devices()
                .map(|d| d.collect())
                .unwrap_or_default()
        };
        let lw = w.to_lowercase();
        let found = list
            .iter()
            .position(|d| device_id(d).as_deref() == Some(w))
            .or_else(|| {
                list.iter()
                    .position(|d| device_name(d).to_lowercase().contains(&lw))
            });
        if let Some(i) = found {
            return list.into_iter().nth(i).map(|d| (d, false));
        }
        log::warn!(
            "áudio: dispositivo de {} salvo não encontrado ({w}); usando o padrão do sistema",
            if input { "entrada" } else { "saída" }
        );
        fell_back = true;
    }
    default_device(&host, input).map(|d| (d, fell_back))
}

/// Dispositivo padrão do sistema, como endpoint ESPECÍFICO (resolvido pelo id), nunca como o "handle
/// padrão virtual" do cpal.
///
/// O handle virtual ativa o cliente de áudio por `ActivateAudioInterfaceAsync`; com um fluxo de entrada
/// aberto num handle padrão, ativar a saída num handle padrão falha com `RPC_E_CHANGED_MODE`
/// (0x80010106, "Não é possível alterar o modo de thread") e o Spark ficava mudo quando o monitor acordava.
/// Reproduzido em `examples/com_mode.rs --mic`. Com endpoint específico a ativação é a clássica
/// (`IMMDevice::Activate`); quem acompanha a troca do padrão somos nós (`devices::DefaultWatch`).
fn default_device(host: &cpal::Host, input: bool) -> Option<Device> {
    let handle = if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    }?;
    let Some(id) = device_id(&handle) else {
        return Some(handle);
    };
    let list: Vec<Device> = if input {
        host.input_devices()
            .map(|d| d.collect())
            .unwrap_or_default()
    } else {
        host.output_devices()
            .map(|d| d.collect())
            .unwrap_or_default()
    };
    Some(
        list.into_iter()
            .find(|d| device_id(d).as_deref() == Some(id.as_str()))
            .unwrap_or(handle),
    )
}

fn err_handler(
    broken: Arc<AtomicBool>,
    route_changed: Arc<AtomicBool>,
    what: &'static str,
) -> impl FnMut(Error) + Send + 'static {
    move |e: Error| match e.kind() {
        ErrorKind::Xrun | ErrorKind::RealtimeDenied => {}
        // O WASAPI não religa o fluxo ao novo padrão: o fluxo continua no dispositivo antigo.
        ErrorKind::DeviceChanged | ErrorKind::StreamInvalidated => {
            log::info!("áudio: a rota de {what} mudou; vou reabrir");
            route_changed.store(true, Ordering::SeqCst);
        }
        _ => {
            log::warn!("erro no fluxo de {what}: {e}");
            broken.store(true, Ordering::SeqCst);
        }
    }
}

/// Abre o microfone. `on_chunk` recebe áudio mono f32 na taxa nativa do dispositivo (`Open::rate`).
pub fn open_input(
    wanted: Option<&str>,
    on_chunk: impl FnMut(Vec<f32>) + Send + 'static,
) -> Result<Open, String> {
    let (device, fell_back) =
        find_device(true, wanted).ok_or_else(|| "nenhum microfone encontrado".to_string())?;
    let name = device_name(&device);
    let id = device_id(&device).unwrap_or_default();
    let supported = device
        .default_input_config()
        .map_err(|e| format!("configuração do microfone '{name}': {e}"))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let broken = Arc::new(AtomicBool::new(false));
    let route_changed = Arc::new(AtomicBool::new(false));
    let err = err_handler(broken.clone(), route_changed.clone(), "entrada");
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    // O callback só escreve no ring (sem alocar/bloquear); uma thread à parte repassa os blocos.
    let ring = Arc::new(Ring::new(1 << 18));
    let pump_stop = Arc::new(AtomicBool::new(false));
    let stream = match format {
        SampleFormat::F32 => build_in::<f32>(&device, config, channels, ring.clone(), err),
        SampleFormat::I16 => build_in::<i16>(&device, config, channels, ring.clone(), err),
        SampleFormat::I32 => build_in::<i32>(&device, config, channels, ring.clone(), err),
        SampleFormat::U16 => build_in::<u16>(&device, config, channels, ring.clone(), err),
        other => {
            return Err(format!(
                "formato de áudio do microfone não suportado: {other}"
            ));
        }
    }
    .map_err(|e| format!("abrir microfone '{name}': {e}"))?;
    stream
        .play()
        .map_err(|e| format!("iniciar microfone '{name}': {e}"))?;
    spawn_pump(ring, pump_stop.clone(), on_chunk)?;
    Ok(Open {
        _stream: stream,
        rate,
        name,
        id,
        fell_back,
        route_changed,
        broken,
        pump_stop,
    })
}

/// Thread que drena o ring de entrada a cada 10 ms e entrega blocos mono (na taxa nativa).
fn spawn_pump(
    ring: Arc<Ring>,
    stop: Arc<AtomicBool>,
    mut on_chunk: impl FnMut(Vec<f32>) + Send + 'static,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("spark-voice-pump".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(10));
                let n = ring.len();
                if n > 0 {
                    let mut v = vec![0.0f32; n];
                    let got = ring.pop_into(&mut v);
                    v.truncate(got);
                    on_chunk(v);
                }
            }
        })
        .map(|_| ())
        .map_err(|e| format!("thread de áudio: {e}"))
}

fn build_in<T>(
    device: &Device,
    config: StreamConfig,
    channels: usize,
    ring: Arc<Ring>,
    err: impl FnMut(Error) + Send + 'static,
) -> Result<Stream, Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = channels.max(1);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            // Tempo real: sem alocação, locks ou canais. Mistura para mono em lotes na pilha.
            let mut batch = [0.0f32; 256];
            let mut n = 0;
            for frame in data.chunks(channels) {
                let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                batch[n] = sum / frame.len() as f32;
                n += 1;
                if n == batch.len() {
                    ring.push_slice(&batch); // cheio => descarta (o worker está atrasado)
                    n = 0;
                }
            }
            if n > 0 {
                ring.push_slice(&batch[..n]);
            }
        },
        err,
        None,
    )
}

/// Abre a saída. `fill` preenche um buffer mono f32 (frames) na taxa `Open::rate`.
pub fn open_output(
    wanted: Option<&str>,
    fill: impl FnMut(&mut [f32]) + Send + 'static,
) -> Result<Open, String> {
    let (device, fell_back) = find_device(false, wanted)
        .ok_or_else(|| "nenhuma saída de áudio encontrada".to_string())?;
    let name = device_name(&device);
    let id = device_id(&device).unwrap_or_default();
    let supported = device
        .default_output_config()
        .map_err(|e| format!("configuração da saída '{name}': {e}"))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let broken = Arc::new(AtomicBool::new(false));
    let route_changed = Arc::new(AtomicBool::new(false));
    let err = err_handler(broken.clone(), route_changed.clone(), "saída");
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    let pump_stop = Arc::new(AtomicBool::new(false));
    let stream = match format {
        SampleFormat::F32 => build_out::<f32>(&device, config, channels, fill, err),
        SampleFormat::I16 => build_out::<i16>(&device, config, channels, fill, err),
        SampleFormat::I32 => build_out::<i32>(&device, config, channels, fill, err),
        SampleFormat::U16 => build_out::<u16>(&device, config, channels, fill, err),
        other => return Err(format!("formato de áudio da saída não suportado: {other}")),
    }
    .map_err(|e| format!("abrir saída '{name}': {e}"))?;
    stream
        .play()
        .map_err(|e| format!("iniciar saída '{name}': {e}"))?;
    Ok(Open {
        _stream: stream,
        rate,
        name,
        id,
        fell_back,
        route_changed,
        broken,
        pump_stop,
    })
}

fn build_out<T>(
    device: &Device,
    config: StreamConfig,
    channels: usize,
    mut fill: impl FnMut(&mut [f32]) + Send + 'static,
    err: impl FnMut(Error) + Send + 'static,
) -> Result<Stream, Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = channels.max(1);
    // Reserva folgada: `resize` dentro da capacidade não aloca no callback.
    let mut mono: Vec<f32> = Vec::with_capacity(32_768);
    device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let frames = data.len() / channels;
            mono.resize(frames, 0.0);
            fill(&mut mono);
            for (frame, s) in data.chunks_mut(channels).zip(mono.iter()) {
                let v = T::from_sample(*s);
                for out in frame.iter_mut() {
                    *out = v;
                }
            }
        },
        err,
        None,
    )
}
