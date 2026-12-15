//! Binary/text resource format sniffing.

/// Recognised resource formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceFormat {
    /// DBPF package.
    Dbpf,
    /// RenderWare 4 model/texture container.
    Rw4,
    /// Binary property file.
    Prop,
    /// DirectDraw Surface texture.
    Dds,
    /// PNG image.
    Png,
    /// Wwise sound bank.
    WwiseBnk,
    /// ArgScript text.
    ArgScript,
    /// EcoGame data.
    EcoGame,
    /// Locale JSON text.
    LocaleJson,
    /// Not recognised.
    Unknown,
}

const RW4_MAGIC: [u8; 8] = [0x89, b'r', b'w', b'4', b'w', b'3', b'2', 0x00];
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

impl ResourceFormat {
    /// Sniffs the format from the leading bytes of a payload.
    pub fn detect(data: &[u8]) -> Self {
        if data.starts_with(b"DBPF") {
            return Self::Dbpf;
        }
        if data.starts_with(&RW4_MAGIC) {
            return Self::Rw4;
        }
        if data.starts_with(&PNG_MAGIC) {
            return Self::Png;
        }
        if data.starts_with(b"DDS ") {
            return Self::Dds;
        }
        if data.starts_with(b"BKHD") {
            return Self::WwiseBnk;
        }
        if data.starts_with(b"PROP") {
            return Self::Prop;
        }
        if data.starts_with(b"ECOG") {
            return Self::EcoGame;
        }
        let Ok(text) = std::str::from_utf8(data) else {
            return Self::Unknown;
        };
        let t = text.trim_start_matches('\u{feff}').trim_start();
        if t.starts_with('{') && t.contains('"') {
            return Self::LocaleJson;
        }
        if t.starts_with("#!") || t.to_ascii_lowercase().starts_with("#argscript") {
            return Self::ArgScript;
        }
        Self::Unknown
    }

    /// Short lowercase name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Dbpf => "dbpf",
            Self::Rw4 => "rw4",
            Self::Prop => "prop",
            Self::Dds => "dds",
            Self::Png => "png",
            Self::WwiseBnk => "bnk",
            Self::ArgScript => "argscript",
            Self::EcoGame => "ecogame",
            Self::LocaleJson => "locale-json",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the format is stored as text.
    pub fn is_text(self) -> bool {
        matches!(self, Self::ArgScript | Self::LocaleJson)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbpf() {
        assert_eq!(ResourceFormat::detect(b"DBPF\x03\0\0\0"), ResourceFormat::Dbpf);
    }

    #[test]
    fn rw4() {
        assert_eq!(ResourceFormat::detect(&RW4_MAGIC), ResourceFormat::Rw4);
    }

    #[test]
    fn png() {
        assert_eq!(ResourceFormat::detect(&PNG_MAGIC), ResourceFormat::Png);
    }

    #[test]
    fn dds_bnk_prop_eco() {
        assert_eq!(ResourceFormat::detect(b"DDS |"), ResourceFormat::Dds);
        assert_eq!(ResourceFormat::detect(b"BKHD...."), ResourceFormat::WwiseBnk);
        assert_eq!(ResourceFormat::detect(b"PROP...."), ResourceFormat::Prop);
        assert_eq!(ResourceFormat::detect(b"ECOG...."), ResourceFormat::EcoGame);
    }

    #[test]
    fn json() {
        assert_eq!(
            ResourceFormat::detect(b"  {\"a\": 1}"),
            ResourceFormat::LocaleJson
        );
        assert_eq!(ResourceFormat::detect(b"{}"), ResourceFormat::Unknown);
    }

    #[test]
    fn json_bom() {
        assert_eq!(
            ResourceFormat::detect("\u{feff}{\"k\":\"v\"}".as_bytes()),
            ResourceFormat::LocaleJson
        );
    }

    #[test]
    fn argscript() {
        assert_eq!(ResourceFormat::detect(b"#!script\nrun"), ResourceFormat::ArgScript);
        assert_eq!(ResourceFormat::detect(b"#ArgScript 1"), ResourceFormat::ArgScript);
    }

    #[test]
    fn unknown_cases() {
        assert_eq!(ResourceFormat::detect(b""), ResourceFormat::Unknown);
        assert_eq!(ResourceFormat::detect(&[0xFF, 0xFE, 0x00]), ResourceFormat::Unknown);
        assert_eq!(ResourceFormat::detect(b"DB"), ResourceFormat::Unknown);
    }

    #[test]
    fn names_and_text() {
        assert_eq!(ResourceFormat::Dbpf.name(), "dbpf");
        assert_eq!(ResourceFormat::Unknown.name(), "unknown");
        assert!(ResourceFormat::ArgScript.is_text());
        assert!(!ResourceFormat::Png.is_text());
    }
}
