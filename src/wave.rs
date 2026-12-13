//! Keep Rodio's decoder, mixer and Sink controls. Feed Windows through WinMM
//! on a dedicated thread so the terminal never owns audio buffers.
use anyhow::{bail, ensure, Result};
use rodio::mixer::{mixer, Mixer};
use std::{
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{core::PSTR, Win32::Media::Audio::*};

const RATE: u32 = 44100;
const SAMPLES: usize = RATE as usize / 50 * 2; // 20 ms, stereo
const SIZE: u32 = std::mem::size_of::<WAVEHDR>() as u32;

pub struct OutputStream {
    mixer: Mixer,
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}
impl OutputStream {
    pub fn open() -> Result<Self> {
        let (mixer, mut source) = mixer(2, RATE);
        let (ready, opened) = mpsc::sync_channel(1);
        let (stop, requests) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("void-wave".into())
            .spawn(move || {
                let mut device = match Device::open() {
                    Ok(device) => device,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                let mut i = 0;
                loop {
                    if !matches!(requests.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        break;
                    }
                    match device.submit(i, &mut source) {
                        Ok(true) => i = (i + 1) % device.buffers.len(),
                        Ok(false) => thread::sleep(Duration::from_millis(4)),
                        Err(_) => break,
                    }
                }
            })?;
        opened.recv()??;
        Ok(Self {
            mixer,
            stop,
            thread: Some(thread),
        })
    }
    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }
    pub fn failed(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}
impl Drop for OutputStream {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

// WinMM borrows both allocations until successful unprepare. Use stable raw
// addresses throughout that interval, including while dropping the device.
struct Buffer {
    header: *mut WAVEHDR,
    samples: *mut [i16; SAMPLES],
    prepared: bool,
}
impl Buffer {
    fn new() -> Self {
        let samples = Box::into_raw(Box::new([0i16; SAMPLES]));
        let header = Box::into_raw(Box::new(WAVEHDR {
            lpData: PSTR(samples.cast()),
            dwBufferLength: (SAMPLES * 2) as u32,
            ..Default::default()
        }));
        Self {
            samples,
            header,
            prepared: false,
        }
    }
}
struct Device {
    handle: HWAVEOUT,
    buffers: [Buffer; 3],
}
impl Device {
    fn open() -> Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = HWAVEOUT::default();
        // The format is valid for the call. No callback or shared event handle.
        let code =
            unsafe { waveOutOpen(Some(&mut handle), WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) };
        ensure!(code == 0, "Could not open Windows audio output ({code})");
        Ok(Self {
            handle,
            buffers: std::array::from_fn(|_| Buffer::new()),
        })
    }
    fn submit(&mut self, index: usize, source: &mut impl Iterator<Item = f32>) -> Result<bool> {
        let b = &mut self.buffers[index];
        // The device and buffers are created, used and destroyed on this thread.
        // Never read or write the memory while it belongs to the driver.
        unsafe {
            if b.prepared {
                match waveOutUnprepareHeader(self.handle, b.header, SIZE) {
                    WAVERR_STILLPLAYING => return Ok(false),
                    0 => b.prepared = false,
                    code => bail!("WinMM unprepare {code}"),
                }
            }
            for sample in &mut *b.samples {
                *sample = (source.next().unwrap_or(0.).clamp(-1., 1.) * 32767.).round() as i16;
            }
            (*b.header).dwFlags = 0;
            ensure!(
                waveOutPrepareHeader(self.handle, b.header, SIZE) == 0,
                "WinMM prepare"
            );
            b.prepared = true;
            ensure!(
                waveOutWrite(self.handle, b.header, SIZE) == 0,
                "WinMM write"
            );
        }
        Ok(true)
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        // Reset returns queued audio. Only free allocations the driver has
        // released, even if a device has been unplugged during playback.
        unsafe {
            let _ = waveOutReset(self.handle);
            for b in &self.buffers {
                if !b.prepared || waveOutUnprepareHeader(self.handle, b.header, SIZE) == 0 {
                    drop(Box::from_raw(b.header));
                    drop(Box::from_raw(b.samples));
                }
            }
            let _ = waveOutClose(self.handle);
        }
    }
}
