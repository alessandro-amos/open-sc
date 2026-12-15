//! Typed `HIRC` object hierarchy parser.
//!
//! Object bodies use a normalised layout: containers start with a
//! `u32` child count followed by child ids; remaining bytes are kept raw.
//! Type ids 24 (`State`) and 25 (`RtpcCurve`) are loader-assigned.

use crate::bnk::{Reader, put32};
use crate::{Error, Result};

/// Settings object.
pub const TYPE_SETTINGS: u8 = 1;
/// Sound SFX/voice.
pub const TYPE_SOUND: u8 = 2;
/// Event action.
pub const TYPE_ACTION: u8 = 3;
/// Event.
pub const TYPE_EVENT: u8 = 4;
/// Random/sequence container.
pub const TYPE_RAN_SEQ: u8 = 5;
/// Switch container.
pub const TYPE_SWITCH: u8 = 6;
/// Actor-mixer.
pub const TYPE_ACTOR_MIXER: u8 = 7;
/// Bus.
pub const TYPE_BUS: u8 = 8;
/// Layer container.
pub const TYPE_LAYER: u8 = 9;
/// Music segment.
pub const TYPE_MUSIC_SEGMENT: u8 = 10;
/// Music track.
pub const TYPE_MUSIC_TRACK: u8 = 11;
/// Music switch container.
pub const TYPE_MUSIC_SWITCH: u8 = 12;
/// Music random/sequence container.
pub const TYPE_MUSIC_RAN_SEQ: u8 = 13;
/// Attenuation.
pub const TYPE_ATTENUATION: u8 = 14;
/// Custom FX.
pub const TYPE_FX_CUSTOM: u8 = 19;
/// State.
pub const TYPE_STATE: u8 = 24;
/// RTPC curve.
pub const TYPE_RTPC_CURVE: u8 = 25;

/// Action type value for "Play".
pub const ACTION_PLAY: u16 = 0x0403;

/// How a sound's media is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamType {
    /// Embedded in the bank.
    Embedded,
    /// Streamed from an external `.wem`.
    Streamed,
    /// Prefetched head embedded, remainder streamed.
    Prefetch,
}

impl StreamType {
    /// Decodes the raw value.
    pub fn from_raw(v: u32) -> Result<Self> {
        match v {
            0 => Ok(Self::Embedded),
            1 => Ok(Self::Streamed),
            2 => Ok(Self::Prefetch),
            _ => Err(Error::Invalid("unknown stream type")),
        }
    }

    /// Encodes to the raw value.
    pub fn to_raw(self) -> u32 {
        match self {
            Self::Embedded => 0,
            Self::Streamed => 1,
            Self::Prefetch => 2,
        }
    }
}

/// Sound object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundSfx {
    /// Plugin id.
    pub plugin_id: u32,
    /// Delivery mode.
    pub stream_type: StreamType,
    /// Source/media id.
    pub source_id: u32,
    /// In-memory media size.
    pub media_size: u32,
    /// Remaining raw parameters.
    pub params: Vec<u8>,
}

/// Event action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventAction {
    /// Action type (high byte = scope).
    pub action_type: u16,
    /// Target object id.
    pub target_id: u32,
    /// Raw parameters.
    pub params: Vec<u8>,
}

/// Container with children.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChildList {
    /// Child ids.
    pub children: Vec<u32>,
    /// Raw remainder.
    pub params: Vec<u8>,
}

/// Bus object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bus {
    /// Parent bus id (0 for master).
    pub parent_id: u32,
    /// Raw remainder.
    pub params: Vec<u8>,
}

/// Curve point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurvePoint {
    /// X.
    pub x: f32,
    /// Y.
    pub y: f32,
}

/// Attenuation curve.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Attenuation {
    /// Curve points.
    pub points: Vec<CurvePoint>,
}

/// RTPC curve.
#[derive(Debug, Clone, PartialEq)]
pub struct RtpcCurve {
    /// Game parameter id.
    pub game_parameter_id: u32,
    /// Curve points.
    pub points: Vec<CurvePoint>,
}

/// Custom FX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxCustom {
    /// Plugin id.
    pub plugin_id: u32,
    /// Plugin parameter blob.
    pub params: Vec<u8>,
}

/// Property list (id, value).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PropList {
    /// Properties.
    pub props: Vec<(u16, f32)>,
}

/// Typed object body.
#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub enum HircBody {
    Settings(PropList),
    SoundSfxVoice(SoundSfx),
    EventAction(EventAction),
    Event { actions: Vec<u32> },
    RanSeqCntr(ChildList),
    SwitchCntr(ChildList),
    ActorMixer(ChildList),
    Bus(Bus),
    LayerCntr(ChildList),
    MusicSegment(ChildList),
    MusicTrack(ChildList),
    MusicSwitchCntr(ChildList),
    MusicRanSeqCntr(ChildList),
    Attenuation(Attenuation),
    FxCustom(FxCustom),
    State(PropList),
    RtpcCurve(RtpcCurve),
    Unknown { type_id: u8, data: Vec<u8> },
}

impl HircBody {
    /// The wire type id.
    pub fn type_id(&self) -> u8 {
        match self {
            Self::Settings(_) => TYPE_SETTINGS,
            Self::SoundSfxVoice(_) => TYPE_SOUND,
            Self::EventAction(_) => TYPE_ACTION,
            Self::Event { .. } => TYPE_EVENT,
            Self::RanSeqCntr(_) => TYPE_RAN_SEQ,
            Self::SwitchCntr(_) => TYPE_SWITCH,
            Self::ActorMixer(_) => TYPE_ACTOR_MIXER,
            Self::Bus(_) => TYPE_BUS,
            Self::LayerCntr(_) => TYPE_LAYER,
            Self::MusicSegment(_) => TYPE_MUSIC_SEGMENT,
            Self::MusicTrack(_) => TYPE_MUSIC_TRACK,
            Self::MusicSwitchCntr(_) => TYPE_MUSIC_SWITCH,
            Self::MusicRanSeqCntr(_) => TYPE_MUSIC_RAN_SEQ,
            Self::Attenuation(_) => TYPE_ATTENUATION,
            Self::FxCustom(_) => TYPE_FX_CUSTOM,
            Self::State(_) => TYPE_STATE,
            Self::RtpcCurve(_) => TYPE_RTPC_CURVE,
            Self::Unknown { type_id, .. } => *type_id,
        }
    }
}

/// One hierarchy object.
#[derive(Debug, Clone, PartialEq)]
pub struct HircObject {
    /// Object id.
    pub id: u32,
    /// Typed body.
    pub body: HircBody,
}

impl HircObject {
    /// Child ids for container objects (empty otherwise).
    pub fn children(&self) -> &[u32] {
        match &self.body {
            HircBody::RanSeqCntr(c)
            | HircBody::SwitchCntr(c)
            | HircBody::ActorMixer(c)
            | HircBody::LayerCntr(c)
            | HircBody::MusicSegment(c)
            | HircBody::MusicTrack(c)
            | HircBody::MusicSwitchCntr(c)
            | HircBody::MusicRanSeqCntr(c) => &c.children,
            _ => &[],
        }
    }
}

fn read_children(r: &mut Reader<'_>) -> Result<ChildList> {
    let n = r.read_u32()?;
    let mut children = Vec::new();
    for _ in 0..n {
        children.push(r.read_u32()?);
    }
    Ok(ChildList { children, params: r.rest().to_vec() })
}

fn read_points(r: &mut Reader<'_>) -> Result<Vec<CurvePoint>> {
    let n = r.read_u16()?;
    let mut pts = Vec::new();
    for _ in 0..n {
        pts.push(CurvePoint { x: r.read_f32()?, y: r.read_f32()? });
    }
    Ok(pts)
}

fn read_props(r: &mut Reader<'_>) -> Result<PropList> {
    let n = r.read_u16()?;
    let mut props = Vec::new();
    for _ in 0..n {
        props.push((r.read_u16()?, r.read_f32()?));
    }
    Ok(PropList { props })
}

/// Parses one object body.
pub fn parse_body(type_id: u8, body: &[u8]) -> Result<HircBody> {
    let mut r = Reader::new(body);
    Ok(match type_id {
        TYPE_SETTINGS => HircBody::Settings(read_props(&mut r)?),
        TYPE_SOUND => HircBody::SoundSfxVoice(SoundSfx {
            plugin_id: r.read_u32()?,
            stream_type: StreamType::from_raw(r.read_u32()?)?,
            source_id: r.read_u32()?,
            media_size: r.read_u32()?,
            params: r.rest().to_vec(),
        }),
        TYPE_ACTION => HircBody::EventAction(EventAction {
            action_type: r.read_u16()?,
            target_id: r.read_u32()?,
            params: r.rest().to_vec(),
        }),
        TYPE_EVENT => {
            let n = r.read_u32()?;
            let mut actions = Vec::new();
            for _ in 0..n {
                actions.push(r.read_u32()?);
            }
            HircBody::Event { actions }
        }
        TYPE_RAN_SEQ => HircBody::RanSeqCntr(read_children(&mut r)?),
        TYPE_SWITCH => HircBody::SwitchCntr(read_children(&mut r)?),
        TYPE_ACTOR_MIXER => HircBody::ActorMixer(read_children(&mut r)?),
        TYPE_BUS => HircBody::Bus(Bus { parent_id: r.read_u32()?, params: r.rest().to_vec() }),
        TYPE_LAYER => HircBody::LayerCntr(read_children(&mut r)?),
        TYPE_MUSIC_SEGMENT => HircBody::MusicSegment(read_children(&mut r)?),
        TYPE_MUSIC_TRACK => HircBody::MusicTrack(read_children(&mut r)?),
        TYPE_MUSIC_SWITCH => HircBody::MusicSwitchCntr(read_children(&mut r)?),
        TYPE_MUSIC_RAN_SEQ => HircBody::MusicRanSeqCntr(read_children(&mut r)?),
        TYPE_ATTENUATION => HircBody::Attenuation(Attenuation { points: read_points(&mut r)? }),
        TYPE_FX_CUSTOM => {
            HircBody::FxCustom(FxCustom { plugin_id: r.read_u32()?, params: r.rest().to_vec() })
        }
        TYPE_STATE => HircBody::State(read_props(&mut r)?),
        TYPE_RTPC_CURVE => HircBody::RtpcCurve(RtpcCurve {
            game_parameter_id: r.read_u32()?,
            points: read_points(&mut r)?,
        }),
        other => HircBody::Unknown { type_id: other, data: body.to_vec() },
    })
}

/// Parses a whole `HIRC` payload.
pub fn parse_hirc(data: &[u8]) -> Result<Vec<HircObject>> {
    let mut r = Reader::new(data);
    let count = r.read_u32()?;
    let mut out = Vec::new();
    for _ in 0..count {
        let type_id = r.read_u8()?;
        let size = r.read_u32()? as usize;
        if size < 4 {
            return Err(Error::Invalid("object size below id field"));
        }
        let id = r.read_u32()?;
        let body = r.bytes(size - 4)?;
        out.push(HircObject { id, body: parse_body(type_id, body)? });
    }
    Ok(out)
}

/// Encodes a sound body.
pub fn encode_sound(plugin_id: u32, st: StreamType, source_id: u32, media_size: u32) -> Vec<u8> {
    let mut v = Vec::new();
    put32(&mut v, plugin_id);
    put32(&mut v, st.to_raw());
    put32(&mut v, source_id);
    put32(&mut v, media_size);
    v
}

/// Encodes an action body.
pub fn encode_action(action_type: u16, target_id: u32) -> Vec<u8> {
    let mut v = action_type.to_le_bytes().to_vec();
    put32(&mut v, target_id);
    v
}

/// Encodes an event body.
pub fn encode_event(actions: &[u32]) -> Vec<u8> {
    encode_children(actions)
}

/// Encodes a child-list body (count + ids).
pub fn encode_children(ids: &[u32]) -> Vec<u8> {
    let mut v = Vec::new();
    put32(&mut v, ids.len() as u32);
    for id in ids {
        put32(&mut v, *id);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(t: u8, id: u32, body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        put32(&mut v, 1);
        v.push(t);
        put32(&mut v, body.len() as u32 + 4);
        put32(&mut v, id);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn stream_type_round_trip() {
        for v in 0..3 {
            assert_eq!(StreamType::from_raw(v).unwrap().to_raw(), v);
        }
        assert!(StreamType::from_raw(3).is_err());
    }

    #[test]
    fn sound() {
        let mut b = encode_sound(4, StreamType::Streamed, 77, 10);
        b.extend_from_slice(&[1, 2]);
        let o = parse_hirc(&wrap(TYPE_SOUND, 5, &b)).unwrap();
        match &o[0].body {
            HircBody::SoundSfxVoice(s) => {
                assert_eq!(s.source_id, 77);
                assert_eq!(s.stream_type, StreamType::Streamed);
                assert_eq!(s.params, vec![1, 2]);
            }
            _ => panic!("wrong variant"),
        }
        assert_eq!(o[0].id, 5);
    }

    #[test]
    fn sound_bad_stream_type() {
        let mut b = Vec::new();
        for x in [0u32, 9, 0, 0] {
            put32(&mut b, x);
        }
        assert!(parse_hirc(&wrap(TYPE_SOUND, 1, &b)).is_err());
    }

    #[test]
    fn action_and_event() {
        let o = parse_hirc(&wrap(TYPE_ACTION, 1, &encode_action(ACTION_PLAY, 9))).unwrap();
        assert_eq!(
            o[0].body,
            HircBody::EventAction(EventAction { action_type: ACTION_PLAY, target_id: 9, params: vec![] })
        );
        let o = parse_hirc(&wrap(TYPE_EVENT, 2, &encode_event(&[1, 2, 3]))).unwrap();
        assert_eq!(o[0].body, HircBody::Event { actions: vec![1, 2, 3] });
    }

    #[test]
    fn containers() {
        for t in [
            TYPE_RAN_SEQ,
            TYPE_SWITCH,
            TYPE_ACTOR_MIXER,
            TYPE_LAYER,
            TYPE_MUSIC_SEGMENT,
            TYPE_MUSIC_TRACK,
            TYPE_MUSIC_SWITCH,
            TYPE_MUSIC_RAN_SEQ,
        ] {
            let o = parse_hirc(&wrap(t, 8, &encode_children(&[4, 5]))).unwrap();
            assert_eq!(o[0].children(), &[4, 5]);
            assert_eq!(o[0].body.type_id(), t);
        }
    }

    #[test]
    fn children_empty_for_non_container() {
        let o = parse_hirc(&wrap(TYPE_EVENT, 2, &encode_event(&[1]))).unwrap();
        assert!(o[0].children().is_empty());
    }

    #[test]
    fn container_truncated_children() {
        let mut b = Vec::new();
        put32(&mut b, 1000);
        assert!(parse_hirc(&wrap(TYPE_SWITCH, 1, &b)).is_err());
    }

    #[test]
    fn bus_and_fx() {
        let mut b = Vec::new();
        put32(&mut b, 3);
        b.push(7);
        let o = parse_hirc(&wrap(TYPE_BUS, 1, &b)).unwrap();
        assert_eq!(o[0].body, HircBody::Bus(Bus { parent_id: 3, params: vec![7] }));
        let mut f = Vec::new();
        put32(&mut f, 0x1234);
        f.extend_from_slice(&[1, 1]);
        let o = parse_hirc(&wrap(TYPE_FX_CUSTOM, 1, &f)).unwrap();
        assert_eq!(o[0].body, HircBody::FxCustom(FxCustom { plugin_id: 0x1234, params: vec![1, 1] }));
    }

    fn points_bytes(pts: &[(f32, f32)]) -> Vec<u8> {
        let mut v = (pts.len() as u16).to_le_bytes().to_vec();
        for (x, y) in pts {
            v.extend_from_slice(&x.to_le_bytes());
            v.extend_from_slice(&y.to_le_bytes());
        }
        v
    }

    #[test]
    fn attenuation_and_rtpc() {
        let b = points_bytes(&[(0.0, 1.0), (10.0, 0.5)]);
        let o = parse_hirc(&wrap(TYPE_ATTENUATION, 1, &b)).unwrap();
        match &o[0].body {
            HircBody::Attenuation(a) => {
                assert_eq!(a.points.len(), 2);
                assert_eq!(a.points[1], CurvePoint { x: 10.0, y: 0.5 });
            }
            _ => panic!(),
        }
        let mut r = Vec::new();
        put32(&mut r, 42);
        r.extend_from_slice(&points_bytes(&[(1.0, 2.0)]));
        let o = parse_hirc(&wrap(TYPE_RTPC_CURVE, 1, &r)).unwrap();
        match &o[0].body {
            HircBody::RtpcCurve(c) => {
                assert_eq!(c.game_parameter_id, 42);
                assert_eq!(c.points.len(), 1);
            }
            _ => panic!(),
        }
    }

    #[test]
    fn attenuation_truncated() {
        let mut b = points_bytes(&[(0.0, 1.0)]);
        b.pop();
        assert!(parse_hirc(&wrap(TYPE_ATTENUATION, 1, &b)).is_err());
    }

    #[test]
    fn props() {
        let mut b = 2u16.to_le_bytes().to_vec();
        for (id, v) in [(1u16, 0.5f32), (2, -3.0)] {
            b.extend_from_slice(&id.to_le_bytes());
            b.extend_from_slice(&v.to_le_bytes());
        }
        for t in [TYPE_SETTINGS, TYPE_STATE] {
            let o = parse_hirc(&wrap(t, 1, &b)).unwrap();
            assert_eq!(o[0].body.type_id(), t);
            match &o[0].body {
                HircBody::Settings(p) | HircBody::State(p) => assert_eq!(p.props, vec![(1, 0.5), (2, -3.0)]),
                _ => panic!(),
            }
        }
    }

    #[test]
    fn unknown_type_preserved() {
        let o = parse_hirc(&wrap(99, 1, &[1, 2, 3])).unwrap();
        assert_eq!(o[0].body, HircBody::Unknown { type_id: 99, data: vec![1, 2, 3] });
        assert_eq!(o[0].body.type_id(), 99);
    }

    #[test]
    fn size_too_small() {
        let mut v = Vec::new();
        put32(&mut v, 1);
        v.push(4);
        put32(&mut v, 2);
        v.extend_from_slice(&[0; 8]);
        assert!(matches!(parse_hirc(&v), Err(Error::Invalid(_))));
    }

    #[test]
    fn empty_and_truncated() {
        let mut v = Vec::new();
        put32(&mut v, 0);
        assert!(parse_hirc(&v).unwrap().is_empty());
        assert!(parse_hirc(&[]).is_err());
        let mut v = Vec::new();
        put32(&mut v, 2);
        assert!(parse_hirc(&v).is_err());
    }

    #[test]
    fn multiple_objects_in_order() {
        let mut v = Vec::new();
        put32(&mut v, 2);
        for id in [11u32, 12] {
            let b = encode_event(&[]);
            v.push(TYPE_EVENT);
            put32(&mut v, b.len() as u32 + 4);
            put32(&mut v, id);
            v.extend_from_slice(&b);
        }
        let o = parse_hirc(&v).unwrap();
        assert_eq!(o.iter().map(|x| x.id).collect::<Vec<_>>(), vec![11, 12]);
    }
}
