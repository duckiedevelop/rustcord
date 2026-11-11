//! Voice-message playback: Ogg/Opus packets decoded on the fly inside the speaker callback,
//! so only the compressed file (~1 KB/s) stays in memory, never the PCM.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct Player {
	pub id: u64,
	_stream: cpal::Stream,
	played: Arc<AtomicU64>,
	done: Arc<AtomicBool>,
}

impl Player {
	/// Seconds played so far.
	pub fn position(&self) -> f32 {
		self.played.load(Ordering::Relaxed) as f32 / 48_000.0
	}
	pub fn done(&self) -> bool {
		self.done.load(Ordering::Relaxed)
	}
}

/// Opus audio packets of an Ogg file, minus the two header packets; plus the pre-skip.
pub fn packets(ogg: &[u8]) -> Result<(Vec<Vec<u8>>, usize), &'static str> {
	let mut out = vec![];
	let mut cur = vec![];
	let mut b = ogg;
	while b.len() >= 27 {
		if &b[..4] != b"OggS" {
			return Err("Not an Ogg file");
		}
		let n = b[26] as usize;
		let table = b.get(27..27 + n).ok_or("Truncated Ogg page")?;
		let mut data = &b[27 + n..];
		for &len in table {
			let seg = data.get(..len as usize).ok_or("Truncated Ogg page")?;
			cur.extend_from_slice(seg);
			data = &data[len as usize..];
			if len < 255 {
				out.push(std::mem::take(&mut cur));
			}
		}
		let page = 27 + n + table.iter().map(|&l| l as usize).sum::<usize>();
		b = &b[page..];
	}
	let head = out.first().filter(|h| h.starts_with(b"OpusHead") && h.len() >= 12).ok_or("Not an Opus voice message")?;
	let preskip = u16::from_le_bytes([head[10], head[11]]) as usize;
	Ok((out.into_iter().skip(2).collect(), preskip))
}

pub fn play(id: u64, ogg: &[u8], output: Option<&str>) -> Result<Player, &'static str> {
	let (packets, preskip) = packets(ogg)?;
	let host = cpal::default_host();
	let device = output
		.and_then(|o| o.parse().ok())
		.and_then(|o| host.device_by_id(&o))
		.or_else(|| host.default_output_device())
		.ok_or("No speaker available")?;
	let cfg = platform::audio::output_config(&device, platform::audio::OutputConfigPreference::Notification)?;
	let (played, done) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
	let src = Source::new(packets, preskip, cfg.sample_rate(), played.clone(), done.clone())?;
	let config = cfg.config();
	let stream = match cfg.sample_format() {
		cpal::SampleFormat::F32 => build::<f32>(&device, config, src),
		cpal::SampleFormat::I16 => build::<i16>(&device, config, src),
		cpal::SampleFormat::I32 => build::<i32>(&device, config, src),
		cpal::SampleFormat::U16 => build::<u16>(&device, config, src),
		_ => Err("Speaker format not supported"),
	}?;
	stream.play().map_err(|_| "Could not start playback")?;
	Ok(Player { id, _stream: stream, played, done })
}

fn build<T: cpal::SizedSample + cpal::FromSample<f32>>(device: &cpal::Device, config: cpal::StreamConfig, mut src: Source) -> Result<cpal::Stream, &'static str> {
	let channels = usize::from(config.channels);
	device
		.build_output_stream(
			config,
			move |data: &mut [T], _| {
				for frame in data.chunks_mut(channels) {
					let s = T::from_sample(src.next());
					frame.fill(s);
				}
			},
			|_| {},
			None,
		)
		.map_err(|_| "Could not open the speaker")
}

/// Mono 48 kHz Opus resampled (linearly) to the speaker rate.
struct Source {
	packets: std::vec::IntoIter<Vec<u8>>,
	decoder: opus2::Decoder,
	pcm: Vec<f32>,
	len: usize,
	pos: f64,
	step: f64,
	skip: usize,
	played: Arc<AtomicU64>,
	done: Arc<AtomicBool>,
}

impl Source {
	fn new(packets: Vec<Vec<u8>>, skip: usize, rate: u32, played: Arc<AtomicU64>, done: Arc<AtomicBool>) -> Result<Self, &'static str> {
		let decoder = opus2::Decoder::new(48_000, opus2::Channels::Mono).map_err(|_| "Opus decoder failed")?;
		Ok(Self { packets: packets.into_iter(), decoder, pcm: vec![0.0; 5760], len: 0, pos: 0.0, step: 48_000.0 / f64::from(rate.max(1)), skip, played, done })
	}

	fn next(&mut self) -> f32 {
		while self.pos as usize >= self.len {
			self.pos -= self.len as f64;
			self.played.fetch_add(self.len as u64, Ordering::Relaxed);
			let Some(p) = self.packets.next() else {
				self.done.store(true, Ordering::Relaxed);
				self.len = 0;
				self.pos = 0.0;
				return 0.0;
			};
			self.len = self.decoder.decode_float(&p, &mut self.pcm, false).unwrap_or(0);
			// Opus pre-skip: encoder warm-up samples at the very start.
			let cut = self.skip.min(self.len);
			self.pcm.copy_within(cut..self.len, 0);
			self.len -= cut;
			self.skip -= cut;
		}
		let i = self.pos as usize;
		let f = (self.pos - i as f64) as f32;
		let a = self.pcm[i];
		let b = if i + 1 < self.len { self.pcm[i + 1] } else { a };
		self.pos += self.step;
		a + (b - a) * f
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn splits_ogg_packets() {
		// One page holding OpusHead (19 bytes), OpusTags (8 bytes) and a 300-byte audio packet (255 + 45).
		let mut head = b"OpusHead".to_vec();
		head.extend_from_slice(&[1, 1, 0x38, 0x01, 0x80, 0xbb, 0, 0, 0, 0, 0]);
		let tags = b"OpusTags".to_vec();
		let audio = vec![7u8; 300];
		let mut page = b"OggS".to_vec();
		page.extend_from_slice(&[0; 22]);
		page.extend_from_slice(&[4, head.len() as u8, tags.len() as u8, 255, 45]);
		page.extend(head.iter().chain(&tags).chain(&audio));
		let (packets, preskip) = super::packets(&page).unwrap();
		assert_eq!(preskip, 312);
		assert_eq!(packets, vec![audio]);
	}

	#[test]
	fn decodes_and_resamples_opus() {
		use std::sync::{Arc, atomic::*};
		let mut enc = opus2::Encoder::new(48_000, opus2::Channels::Mono, opus2::Application::Voip).unwrap();
		let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
		let packets: Vec<Vec<u8>> = (0..10).map(|_| enc.encode_vec_float(&tone, 4000).unwrap()).collect();
		let (played, done) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
		let mut src = super::Source::new(packets, 312, 44_100, played.clone(), done.clone()).unwrap();
		let out: Vec<f32> = (0..44_100 / 5 + 50).map(|_| src.next()).collect();
		let energy = out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32;
		assert!(energy > 0.01, "decoded audio is silent: {energy}");
		assert!(done.load(Ordering::Relaxed), "200 ms of packets should be used up");
		assert!(played.load(Ordering::Relaxed) >= 9000);
	}
}
