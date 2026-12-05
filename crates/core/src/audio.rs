//! Декодирование аудио: `ffmpeg` отдельным процессом → 16 кГц, mono, f32 в [-1, 1].
//!
//! Аудио на диск не пишется: файл с диска ffmpeg читает сам, а байты из памяти отдаются ему через `memfd`
//! (анонимный файл в памяти, по которому можно перематывать: m4a с `moov` в конце из трубы не прочитать).

use std::path::Path;
use std::process::{Command, Stdio};

use crate::Error;

/// Частота дискретизации, которую ждут tinyasr и tinylid.
pub const SAMPLE_RATE: u32 = 16_000;

/// Сколько символов stderr ffmpeg оставлять в сообщении об ошибке.
const STDERR_TAIL: usize = 300;

/// Допуск к пределу длины: кодеки и склейки добавляют паддинг (часовой ogg декодируется в 3600,0–3600,6 с).
const DURATION_SLACK_SEC: f64 = 1.0;

/// Декодированный звук: 16 кГц, mono, 16 бит. Вдвое меньше f32 (час — 115 МБ): движку отдаётся по кускам в f32.
#[derive(Debug, Clone, Default)]
pub struct Pcm(pub Vec<i16>);

impl Pcm {
    /// Из f32 в [-1, 1].
    pub fn from_f32(x: &[f32]) -> Pcm {
        Pcm(x.iter().map(|&v| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16).collect())
    }

    /// Длительность в секундах.
    pub fn duration_sec(&self) -> f64 {
        self.0.len() as f64 / SAMPLE_RATE as f64
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Сэмплы `range` в f32.
    pub fn f32(&self, range: std::ops::Range<usize>) -> Vec<f32> {
        self.0[range].iter().map(|&v| v as f32 / 32768.0).collect()
    }
}

/// Откуда брать аудио.
pub enum Source<'a> {
    File(&'a Path),
    Bytes(&'a [u8]),
}

/// Декодирует `src`; длиннее `max_duration_sec` — ошибка [`Error::TooLong`].
pub fn decode(src: Source<'_>, max_duration_sec: f64) -> Result<Pcm, Error> {
    match src {
        Source::File(p) => {
            if !p.is_file() {
                return Err(Error::BadAudio(format!("файл не найден: {}", p.display())));
            }
            run_ffmpeg(p.as_os_str(), None, max_duration_sec)
        }
        Source::Bytes(b) => {
            if b.is_empty() {
                return Err(Error::BadAudio("пустой файл".into()));
            }
            decode_bytes(b, max_duration_sec)
        }
    }
}

#[cfg(target_os = "linux")]
fn decode_bytes(b: &[u8], max_duration_sec: f64) -> Result<Pcm, Error> {
    let fd = memfd::with_bytes(b).map_err(|e| Error::Internal(format!("memfd: {e}")))?;
    // ffmpeg открывает тот же анонимный файл через /proc; у дескриптора CLOEXEC, в другие процессы он не утекает
    let path = format!("/proc/{}/fd/{}", std::process::id(), memfd::raw(&fd));
    run_ffmpeg(path.as_ref(), None, max_duration_sec)
}

#[cfg(not(target_os = "linux"))]
fn decode_bytes(b: &[u8], max_duration_sec: f64) -> Result<Pcm, Error> {
    run_ffmpeg("pipe:0".as_ref(), Some(b), max_duration_sec)
}

fn run_ffmpeg(input: &std::ffi::OsStr, stdin: Option<&[u8]>, max_duration_sec: f64) -> Result<Pcm, Error> {
    // чуть больше лимита с допуском: если ffmpeg отдал больше, запись слишком длинная
    let limit = format!("{:.3}", max_duration_sec + DURATION_SLACK_SEC + 0.5);
    let mut cmd = Command::new("ffmpeg");
    if stdin.is_none() {
        // с трубой на входе -nostdin нельзя: данные идут через stdin
        cmd.arg("-nostdin");
    }
    cmd.args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-t", &limit, "-map", "0:a:0", "-ac", "1", "-ar", "16000", "-f", "s16le", "-acodec", "pcm_s16le", "pipe:1"])
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| Error::Internal(format!("не удалось запустить ffmpeg: {e}")))?;
    if let Some(data) = stdin {
        use std::io::Write;
        let mut pipe = child.stdin.take().expect("stdin piped");
        let data = data.to_vec();
        // пишем в отдельном потоке: иначе ffmpeg, заполнив stdout, ждёт нас, а мы ждём его
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    // stderr — в отдельном потоке, stdout читаем сами кусками: без промежуточного буфера на всю запись
    let mut stderr = child.stderr.take().expect("stderr piped");
    let err_reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stderr, &mut v);
        v
    });
    let samples = read_s16(child.stdout.take().expect("stdout piped"), max_duration_sec);
    // слишком длинная запись: дальше не читаем, ffmpeg больше не нужен
    if samples.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| Error::Internal(format!("ffmpeg: {e}")))?;
    let stderr = err_reader.join().unwrap_or_default();
    let samples = samples?;
    if !status.success() {
        // путь входа (у memfd — /proc/<pid>/fd/<n>) клиенту ни к чему
        let err = String::from_utf8_lossy(&stderr).replace(&*input.to_string_lossy(), "input");
        let err = err.trim();
        let tail: String = err.chars().rev().take(STDERR_TAIL).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(Error::BadAudio(if tail.is_empty() { format!("ffmpeg завершился с кодом {status}") } else { tail }));
    }
    if samples.is_empty() {
        return Err(Error::BadAudio("в файле нет аудиодорожки или она пустая".into()));
    }
    Ok(Pcm(samples))
}

/// s16le из `r` до конца; больше `max_duration_sec` (с допуском) — [`Error::TooLong`].
fn read_s16(mut r: impl std::io::Read, max_duration_sec: f64) -> Result<Vec<i16>, Error> {
    let max = ((max_duration_sec + DURATION_SLACK_SEC) * SAMPLE_RATE as f64) as usize;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut carry: Option<u8> = None; // нечётный байт с прошлого чтения
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Internal(format!("чтение вывода ffmpeg: {e}"))),
        };
        let mut b = &buf[..n];
        if let Some(lo) = carry.take() {
            out.push(i16::from_le_bytes([lo, b[0]]));
            b = &b[1..];
        }
        let (pairs, rest) = b.as_chunks::<2>();
        carry = rest.first().copied();
        out.extend(pairs.iter().map(|&c| i16::from_le_bytes(c)));
        if out.len() > max {
            return Err(Error::TooLong { max_sec: max_duration_sec });
        }
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
mod memfd {
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    /// Анонимный файл в памяти с содержимым `b`.
    pub fn with_bytes(b: &[u8]) -> std::io::Result<OwnedFd> {
        // SAFETY: имя — корректная C-строка; при успехе возвращается новый дескриптор, которым владеем только мы.
        let fd = unsafe { libc::memfd_create(c"tiny-ovoz-audio".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd только что создан и ни у кого больше нет.
        let mut f = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        f.write_all(b)?;
        Ok(f.into())
    }

    pub fn raw(fd: &OwnedFd) -> RawFd {
        fd.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// WAV 8 кГц, стерео, 16 бит: синус 440 Гц длиной `sec`.
    fn wav_stereo_8k(sec: f32) -> Vec<u8> {
        let rate = 8000u32;
        let n = (rate as f32 * sec) as u32;
        let data_len = n * 4;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * 4).to_le_bytes());
        v.extend_from_slice(&4u16.to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..n {
            let s = ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            v.extend_from_slice(&s.to_le_bytes());
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    #[test]
    fn resamples_to_16k_mono() {
        if !ffmpeg_available() {
            eprintln!("ffmpeg нет — тест пропущен");
            return;
        }
        let pcm = decode(Source::Bytes(&wav_stereo_8k(2.0)), 60.0).unwrap();
        assert!((pcm.duration_sec() - 2.0).abs() < 0.05, "{}", pcm.duration_sec());
        assert!(pcm.0.iter().any(|&s| s.unsigned_abs() > 1000));
    }

    #[test]
    fn s16_reader_handles_odd_reads() {
        /// Отдаёт данные по 3 байта: сэмплы рвутся между чтениями.
        struct Odd(Vec<u8>, usize);
        impl std::io::Read for Odd {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = 3.min(self.0.len() - self.1).min(buf.len());
                buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
                self.1 += n;
                Ok(n)
            }
        }
        let want: Vec<i16> = vec![1, -2, 300, -32768, 32767];
        let bytes: Vec<u8> = want.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(read_s16(Odd(bytes, 0), 60.0).unwrap(), want);
    }

    #[test]
    fn pcm_f32_roundtrip() {
        let p = Pcm::from_f32(&[0.0, 0.5, -1.0, 2.0]);
        let back = p.f32(0..4);
        assert!((back[1] - 0.5).abs() < 1e-3 && back[2] <= -0.999 && back[3] <= 1.0);
    }

    #[test]
    fn too_long() {
        if !ffmpeg_available() {
            return;
        }
        assert!(matches!(decode(Source::Bytes(&wav_stereo_8k(3.0)), 1.0), Err(Error::TooLong { .. })));
    }

    #[test]
    fn garbage_is_bad_audio() {
        if !ffmpeg_available() {
            return;
        }
        match decode(Source::Bytes(b"definitely not audio"), 60.0) {
            Err(Error::BadAudio(m)) => assert!(!m.contains("/proc/"), "{m}"),
            r => panic!("{r:?}"),
        }
        assert!(matches!(decode(Source::Bytes(b""), 60.0), Err(Error::BadAudio(_))));
    }
}
