//! `.wem` RIFF/WAVE header parser.

use crate::bnk::Reader;
use crate::{Error, Result};

/// PCM format tag.
pub const WAVE_FORMAT_PCM: u16 = 0x0001;
/// Microsoft ADPCM format tag.
pub const WAVE_FORMAT_ADPCM: u16 = 0x0002;
/// Wwise Vorbis format tag.
pub const WAVE_FORMAT_WWISE_VORBIS: u16 = 0xFFFF;

/// Codec of a `.wem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WemFormat {
    /// Integer PCM.
    Pcm,
    /// Microsoft ADPCM.
    Adpcm,
    /// Wwise Vorbis.
    WwiseVorbis,
    /// Any other tag.
    Other(u16),
}

impl WemFormat {
    /// Maps a format tag.
    pub fn from_tag(tag: u16) -> Self {
        match tag {
            WAVE_FORMAT_PCM => Self::Pcm,
            WAVE_FORMAT_ADPCM => Self::Adpcm,
            WAVE_FORMAT_WWISE_VORBIS => Self::WwiseVorbis,
            t => Self::Other(t),
        }
    }
}

/// Wwise Vorbis extension fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VorbisInfo {
    /// Channel mask.
    pub channel_mask: u32,
    /// Total PCM sample frames.
    pub total_samples: u32,
    /// Mod-signal word.
    pub mod_signal: u32,
    /// Offset of the setup packet within the data chunk.
    pub setup_packet_offset: u32,
    /// Offset of the first audio packet within the data chunk.
    pub first_audio_packet_offset: u32,
    /// Stream uid.
    pub uid: u32,
    /// log2 of the short block size.
    pub blocksize_0_pow: u8,
    /// log2 of the long block size.
    pub blocksize_1_pow: u8,
}

/// Parsed `.wem` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WemInfo {
    /// Codec.
    pub format: WemFormat,
    /// Channels.
    pub channels: u16,
    /// Sample rate.
    pub sample_rate: u32,
    /// Average bytes per second.
    pub avg_bytes_per_sec: u32,
    /// Block alignment.
    pub block_align: u16,
    /// Bits per sample.
    pub bits_per_sample: u16,
    /// Offset of the data chunk payload in the file.
    pub data_offset: usize,
    /// Size of the data chunk payload.
    pub data_size: usize,
    /// Vorbis extension, if present.
    pub vorbis: Option<VorbisInfo>,
}

const VORB_EXTRA_MIN: usize = 6 + 0x2A;

type ParsedFmt = (WemFormat, u16, u32, u32, u16, u16, Option<VorbisInfo>);

fn parse_fmt(p: &[u8]) -> Result<ParsedFmt> {
    if p.len() < 16 {
        return Err(Error::Invalid("fmt chunk too small"));
    }
    let mut r = Reader::new(p);
    let tag = r.read_u16()?;
    let channels = r.read_u16()?;
    let rate = r.read_u32()?;
    let avg = r.read_u32()?;
    let align = r.read_u16()?;
    let bits = r.read_u16()?;
    let format = WemFormat::from_tag(tag);
    let mut vorbis = None;
    if format == WemFormat::WwiseVorbis {
        let cb = usize::from(r.read_u16()?);
        if cb < VORB_EXTRA_MIN {
            return Err(Error::Invalid("vorbis fmt extra too small"));
        }
        let mut e = Reader::new(r.bytes(cb)?);
        e.skip(2)?;
        let channel_mask = e.read_u32()?;
        let total_samples = e.read_u32()?;
        let mod_signal = e.read_u32()?;
        e.skip(8)?;
        let setup_packet_offset = e.read_u32()?;
        let first_audio_packet_offset = e.read_u32()?;
        e.skip(12)?;
        let uid = e.read_u32()?;
        let blocksize_0_pow = e.read_u8()?;
        let blocksize_1_pow = e.read_u8()?;
        vorbis = Some(VorbisInfo {
            channel_mask,
            total_samples,
            mod_signal,
            setup_packet_offset,
            first_audio_packet_offset,
            uid,
            blocksize_0_pow,
            blocksize_1_pow,
        });
    }
    Ok((format, channels, rate, avg, align, bits, vorbis))
}

impl WemInfo {
    /// Parses a `.wem` header.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Reader::new(data);
        let m = r.bytes(4)?;
        if m != b"RIFF" {
            return Err(Error::BadMagic([m[0], m[1], m[2], m[3]]));
        }
        r.skip(4)?;
        let w = r.bytes(4)?;
        if w != b"WAVE" {
            return Err(Error::BadMagic([w[0], w[1], w[2], w[3]]));
        }
        let mut fmt = None;
        let mut data_loc = None;
        while r.remaining() >= 8 {
            let t = r.bytes(4)?;
            let tag = [t[0], t[1], t[2], t[3]];
            let size = r.read_u32()? as usize;
            let start = r.pos();
            let payload = r.bytes(size)?;
            match &tag {
                b"fmt " => fmt = Some(parse_fmt(payload)?),
                b"data" => data_loc = Some((start, size)),
                _ => {}
            }
            if size % 2 == 1 && r.remaining() > 0 {
                r.skip(1)?;
            }
        }
        let (format, channels, sample_rate, avg_bytes_per_sec, block_align, bits_per_sample, vorbis) =
            fmt.ok_or(Error::MissingSection("fmt "))?;
        let (data_offset, data_size) = data_loc.ok_or(Error::MissingSection("data"))?;
        Ok(Self {
            format,
            channels,
            sample_rate,
            avg_bytes_per_sec,
            block_align,
            bits_per_sample,
            data_offset,
            data_size,
            vorbis,
        })
    }

    /// Returns the data chunk payload from the original file bytes.
    pub fn data_slice<'a>(&self, file: &'a [u8]) -> Result<&'a [u8]> {
        file.get(self.data_offset..self.data_offset + self.data_size).ok_or(Error::Truncated {
            needed: self.data_offset + self.data_size,
            available: file.len(),
        })
    }

    /// Duration in sample frames (0 if unknown).
    pub fn duration_samples(&self) -> u64 {
        let ds = self.data_size as u64;
        let ba = u64::from(self.block_align);
        let ch = u64::from(self.channels);
        match self.format {
            WemFormat::Pcm if ba > 0 => ds / ba,
            WemFormat::Adpcm if ba > 0 && ch > 0 && ba > 7 * ch => {
                (ds / ba) * (((ba - 7 * ch) * 2) / ch + 2)
            }
            WemFormat::WwiseVorbis => self.vorbis.map_or(0, |v| u64::from(v.total_samples)),
            _ => 0,
        }
    }

    /// Duration in seconds (0.0 if unknown or rate is zero).
    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.duration_samples() as f64 / f64::from(self.sample_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], p: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&(p.len() as u32).to_le_bytes());
        out.extend_from_slice(p);
        if p.len() % 2 == 1 {
            out.push(0);
        }
    }

    fn base_fmt(tag: u16, ch: u16, rate: u32, align: u16, bits: u16) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&tag.to_le_bytes());
        f.extend_from_slice(&ch.to_le_bytes());
        f.extend_from_slice(&rate.to_le_bytes());
        f.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        f.extend_from_slice(&align.to_le_bytes());
        f.extend_from_slice(&bits.to_le_bytes());
        f
    }

    fn riff(chunks: &[u8]) -> Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(chunks.len() as u32 + 4).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(chunks);
        v
    }

    fn vorbis_fmt() -> Vec<u8> {
        let mut f = base_fmt(0xFFFF, 2, 44100, 0, 0);
        f.extend_from_slice(&48u16.to_le_bytes());
        let mut e = Vec::new();
        e.extend_from_slice(&0u16.to_le_bytes());
        e.extend_from_slice(&3u32.to_le_bytes()); // mask
        e.extend_from_slice(&1000u32.to_le_bytes()); // samples
        e.extend_from_slice(&0xAAu32.to_le_bytes()); // mod
        e.extend_from_slice(&[0; 8]);
        e.extend_from_slice(&0x10u32.to_le_bytes());
        e.extend_from_slice(&0x20u32.to_le_bytes());
        e.extend_from_slice(&[0; 12]);
        e.extend_from_slice(&0x77u32.to_le_bytes());
        e.push(8);
        e.push(11);
        assert_eq!(e.len(), 48);
        f.extend_from_slice(&e);
        f
    }

    #[test]
    fn pcm16() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(1, 2, 48000, 4, 16));
        chunk(&mut c, b"data", &[0; 400]);
        let f = riff(&c);
        let i = WemInfo::parse(&f).unwrap();
        assert_eq!(i.format, WemFormat::Pcm);
        assert_eq!(i.channels, 2);
        assert_eq!(i.sample_rate, 48000);
        assert_eq!(i.data_size, 400);
        assert_eq!(i.duration_samples(), 100);
        assert_eq!(i.data_slice(&f).unwrap().len(), 400);
        assert!(i.vorbis.is_none());
    }

    #[test]
    fn duration_seconds() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(1, 1, 100, 2, 16));
        chunk(&mut c, b"data", &[0; 200]);
        let i = WemInfo::parse(&riff(&c)).unwrap();
        assert!((i.duration_seconds() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn adpcm_duration() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(2, 1, 22050, 256, 4));
        chunk(&mut c, b"data", &[0; 512]);
        let i = WemInfo::parse(&riff(&c)).unwrap();
        assert_eq!(i.format, WemFormat::Adpcm);
        // (256-7)*2/1+2 = 500 per block, 2 blocks
        assert_eq!(i.duration_samples(), 1000);
    }

    #[test]
    fn vorbis_ext() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &vorbis_fmt());
        chunk(&mut c, b"data", &[1, 2, 3]);
        let i = WemInfo::parse(&riff(&c)).unwrap();
        let v = i.vorbis.unwrap();
        assert_eq!(i.format, WemFormat::WwiseVorbis);
        assert_eq!(v.channel_mask, 3);
        assert_eq!(v.total_samples, 1000);
        assert_eq!(v.setup_packet_offset, 0x10);
        assert_eq!(v.first_audio_packet_offset, 0x20);
        assert_eq!(v.uid, 0x77);
        assert_eq!((v.blocksize_0_pow, v.blocksize_1_pow), (8, 11));
        assert_eq!(i.duration_samples(), 1000);
    }

    #[test]
    fn vorbis_extra_too_small() {
        let mut f = base_fmt(0xFFFF, 1, 1, 0, 0);
        f.extend_from_slice(&2u16.to_le_bytes());
        f.extend_from_slice(&[0, 0]);
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &f);
        chunk(&mut c, b"data", &[]);
        assert!(matches!(WemInfo::parse(&riff(&c)), Err(Error::Invalid(_))));
    }

    #[test]
    fn odd_chunk_padding() {
        let mut c = Vec::new();
        chunk(&mut c, b"junk", &[1, 2, 3]);
        chunk(&mut c, b"fmt ", &base_fmt(1, 1, 8000, 2, 16));
        chunk(&mut c, b"data", &[5, 6]);
        let f = riff(&c);
        let i = WemInfo::parse(&f).unwrap();
        assert_eq!(i.data_slice(&f).unwrap(), &[5, 6]);
    }

    #[test]
    fn bad_magic() {
        assert!(matches!(WemInfo::parse(b"RIFX\0\0\0\0WAVE"), Err(Error::BadMagic(_))));
        assert!(matches!(WemInfo::parse(b"RIFF\0\0\0\0WAVX"), Err(Error::BadMagic(_))));
    }

    #[test]
    fn missing_chunks() {
        let mut c = Vec::new();
        chunk(&mut c, b"data", &[0; 2]);
        assert_eq!(WemInfo::parse(&riff(&c)), Err(Error::MissingSection("fmt ")));
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(1, 1, 1, 1, 8));
        assert_eq!(WemInfo::parse(&riff(&c)), Err(Error::MissingSection("data")));
    }

    #[test]
    fn truncated_data_chunk() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(1, 1, 1, 1, 8));
        chunk(&mut c, b"data", &[0; 10]);
        let mut f = riff(&c);
        f.truncate(f.len() - 4);
        assert!(matches!(WemInfo::parse(&f), Err(Error::Truncated { .. })));
    }

    #[test]
    fn short_fmt_and_empty() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &[0; 8]);
        assert!(WemInfo::parse(&riff(&c)).is_err());
        assert!(WemInfo::parse(&[]).is_err());
    }

    #[test]
    fn other_format_and_zero_rate() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(0x55, 1, 0, 0, 0));
        chunk(&mut c, b"data", &[0; 4]);
        let i = WemInfo::parse(&riff(&c)).unwrap();
        assert_eq!(i.format, WemFormat::Other(0x55));
        assert_eq!(i.duration_samples(), 0);
        assert_eq!(i.duration_seconds(), 0.0);
    }

    #[test]
    fn data_slice_out_of_range() {
        let mut c = Vec::new();
        chunk(&mut c, b"fmt ", &base_fmt(1, 1, 1, 1, 8));
        chunk(&mut c, b"data", &[0; 4]);
        let f = riff(&c);
        let i = WemInfo::parse(&f).unwrap();
        assert!(i.data_slice(&f[..f.len() - 2]).is_err());
    }

    #[test]
    fn format_tags() {
        assert_eq!(WemFormat::from_tag(1), WemFormat::Pcm);
        assert_eq!(WemFormat::from_tag(2), WemFormat::Adpcm);
        assert_eq!(WemFormat::from_tag(0xFFFF), WemFormat::WwiseVorbis);
    }
}
