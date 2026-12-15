//! Vertex formats, vertex/index buffers, sub-meshes and bounding boxes.

use crate::{Error, Result};
use sc_math::Vec3;

/// Semantic usage of a vertex element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ElementUsage {
    /// Position.
    Position,
    /// Normal.
    Normal,
    /// Tangent.
    Tangent,
    /// Colour.
    Color,
    /// Texture coordinate.
    TexCoord,
    /// Bone indices.
    BlendIndices,
    /// Bone weights.
    BlendWeights,
}

/// Storage type of a vertex element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementType {
    /// One f32.
    Float1,
    /// Two f32.
    Float2,
    /// Three f32.
    Float3,
    /// Four f32.
    Float4,
    /// Four raw bytes.
    UByte4,
    /// Four bytes normalised by 1/255.
    UByte4Norm,
}

impl ElementType {
    /// Size in bytes.
    pub const fn size(self) -> usize {
        match self {
            ElementType::Float1 => 4,
            ElementType::Float2 => 8,
            ElementType::Float3 => 12,
            ElementType::Float4 => 16,
            ElementType::UByte4 | ElementType::UByte4Norm => 4,
        }
    }
}

/// One element of a vertex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexElement {
    /// Semantic.
    pub usage: ElementUsage,
    /// Semantic index (e.g. UV set).
    pub usage_index: u8,
    /// Storage type.
    pub ty: ElementType,
    /// Byte offset within the vertex.
    pub offset: u16,
}

/// Vertex layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VertexFormat {
    elements: Vec<VertexElement>,
    stride: u16,
}

impl VertexFormat {
    /// Validate and build a format.
    pub fn new(elements: Vec<VertexElement>, stride: u16) -> Result<Self> {
        if stride == 0 {
            return Err(Error::Invalid("zero vertex stride"));
        }
        for (i, e) in elements.iter().enumerate() {
            if usize::from(e.offset) + e.ty.size() > usize::from(stride) {
                return Err(Error::Invalid("element exceeds stride"));
            }
            if elements[..i]
                .iter()
                .any(|o| o.usage == e.usage && o.usage_index == e.usage_index)
            {
                return Err(Error::Invalid("duplicate element"));
            }
        }
        Ok(Self { elements, stride })
    }

    /// Build a tightly packed format from `(usage, index, type)` triples.
    pub fn packed(items: &[(ElementUsage, u8, ElementType)]) -> Result<Self> {
        let mut off = 0usize;
        let mut elements = Vec::with_capacity(items.len());
        for (u, i, t) in items {
            elements.push(VertexElement {
                usage: *u,
                usage_index: *i,
                ty: *t,
                offset: u16::try_from(off).map_err(|_| Error::Invalid("stride overflow"))?,
            });
            off += t.size();
        }
        let stride = u16::try_from(off).map_err(|_| Error::Invalid("stride overflow"))?;
        Self::new(elements, stride)
    }

    /// Elements.
    pub fn elements(&self) -> &[VertexElement] {
        &self.elements
    }

    /// Vertex stride in bytes.
    pub fn stride(&self) -> usize {
        usize::from(self.stride)
    }

    /// Find an element.
    pub fn find(&self, usage: ElementUsage, index: u8) -> Option<&VertexElement> {
        self.elements
            .iter()
            .find(|e| e.usage == usage && e.usage_index == index)
    }
}

/// Raw vertex data with its format.
#[derive(Debug, Clone, PartialEq)]
pub struct VertexBuffer {
    format: VertexFormat,
    data: Vec<u8>,
}

impl VertexBuffer {
    /// Create a buffer; `data.len()` must be a multiple of the stride.
    pub fn new(format: VertexFormat, data: Vec<u8>) -> Result<Self> {
        if !data.len().is_multiple_of(format.stride()) {
            return Err(Error::Invalid("vertex data not a multiple of stride"));
        }
        Ok(Self { format, data })
    }

    /// Build a position-only (Float3) buffer.
    pub fn from_positions(positions: &[[f32; 3]]) -> Self {
        let format = VertexFormat {
            elements: vec![VertexElement {
                usage: ElementUsage::Position,
                usage_index: 0,
                ty: ElementType::Float3,
                offset: 0,
            }],
            stride: 12,
        };
        let mut data = Vec::with_capacity(positions.len() * 12);
        for p in positions {
            for c in p {
                data.extend_from_slice(&c.to_le_bytes());
            }
        }
        Self { format, data }
    }

    /// Vertex format.
    pub fn format(&self) -> &VertexFormat {
        &self.format
    }

    /// Raw bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Number of vertices.
    pub fn vertex_count(&self) -> usize {
        self.data.len() / self.format.stride()
    }

    fn locate(&self, vertex: usize, usage: ElementUsage, idx: u8) -> Result<(ElementType, &[u8])> {
        let el = self.format.find(usage, idx).ok_or(Error::MissingElement)?;
        let count = self.vertex_count();
        if vertex >= count {
            return Err(Error::IndexOutOfRange {
                index: vertex,
                len: count,
            });
        }
        let begin = vertex * self.format.stride() + usize::from(el.offset);
        let end = begin + el.ty.size();
        Ok((el.ty, &self.data[begin..end]))
    }

    /// Decode an element to four floats (missing components are zero).
    pub fn read_element(&self, vertex: usize, usage: ElementUsage, idx: u8) -> Result<[f32; 4]> {
        let (ty, bytes) = self.locate(vertex, usage, idx)?;
        let mut out = [0.0f32; 4];
        match ty {
            ElementType::UByte4 => {
                for (b, o) in bytes.iter().zip(out.iter_mut()) {
                    *o = f32::from(*b);
                }
            }
            ElementType::UByte4Norm => {
                for (b, o) in bytes.iter().zip(out.iter_mut()) {
                    *o = f32::from(*b) / 255.0;
                }
            }
            _ => {
                for (c, o) in bytes.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                    *o = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                }
            }
        }
        Ok(out)
    }

    /// Read a four-byte element as raw bytes.
    pub fn read_u8x4(&self, vertex: usize, usage: ElementUsage, idx: u8) -> Result<[u8; 4]> {
        let (ty, bytes) = self.locate(vertex, usage, idx)?;
        if !matches!(ty, ElementType::UByte4 | ElementType::UByte4Norm) {
            return Err(Error::Invalid("element is not a byte quad"));
        }
        Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    /// Position of a vertex.
    pub fn position(&self, vertex: usize) -> Result<[f32; 3]> {
        let p = self.read_element(vertex, ElementUsage::Position, 0)?;
        Ok([p[0], p[1], p[2]])
    }
}

/// Index data in 16- or 32-bit form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexBuffer {
    /// 16-bit indices.
    U16(Vec<u16>),
    /// 32-bit indices.
    U32(Vec<u32>),
}

impl IndexBuffer {
    /// Number of indices.
    pub fn len(&self) -> usize {
        match self {
            IndexBuffer::U16(v) => v.len(),
            IndexBuffer::U32(v) => v.len(),
        }
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Index at position `i`.
    pub fn get(&self, i: usize) -> Option<u32> {
        match self {
            IndexBuffer::U16(v) => v.get(i).map(|x| u32::from(*x)),
            IndexBuffer::U32(v) => v.get(i).copied(),
        }
    }

    /// Largest index.
    pub fn max_index(&self) -> Option<u32> {
        match self {
            IndexBuffer::U16(v) => v.iter().max().map(|x| u32::from(*x)),
            IndexBuffer::U32(v) => v.iter().max().copied(),
        }
    }

    /// Index width in bytes.
    pub fn width(&self) -> usize {
        match self {
            IndexBuffer::U16(_) => 2,
            IndexBuffer::U32(_) => 4,
        }
    }

    /// Little-endian serialisation.
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            IndexBuffer::U16(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            IndexBuffer::U32(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        }
    }

    /// Parse little-endian bytes.
    pub fn from_bytes(is_u32: bool, bytes: &[u8]) -> Result<Self> {
        if is_u32 {
            if !bytes.len().is_multiple_of(4) {
                return Err(Error::Invalid("index bytes not a multiple of 4"));
            }
            Ok(IndexBuffer::U32(
                bytes
                    .as_chunks::<4>().0.iter()
                    .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect(),
            ))
        } else {
            if !bytes.len().is_multiple_of(2) {
                return Err(Error::Invalid("index bytes not a multiple of 2"));
            }
            Ok(IndexBuffer::U16(
                bytes
                    .as_chunks::<2>().0.iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect(),
            ))
        }
    }
}

/// Primitive topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimitiveType {
    /// Point list.
    PointList,
    /// Line list.
    LineList,
    /// Triangle list.
    TriangleList,
    /// Triangle strip.
    TriangleStrip,
}

impl PrimitiveType {
    /// Whether `n` indices form a valid draw for this topology.
    pub const fn is_valid_count(self, n: usize) -> bool {
        match self {
            PrimitiveType::PointList => true,
            PrimitiveType::LineList => n.is_multiple_of(2),
            PrimitiveType::TriangleList => n.is_multiple_of(3),
            PrimitiveType::TriangleStrip => n == 0 || n >= 3,
        }
    }

    /// Number of primitives produced from `n` indices.
    pub const fn primitive_count(self, n: usize) -> usize {
        match self {
            PrimitiveType::PointList => n,
            PrimitiveType::LineList => n / 2,
            PrimitiveType::TriangleList => n / 3,
            PrimitiveType::TriangleStrip => n.saturating_sub(2),
        }
    }
}

/// A draw range of a mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubMesh {
    /// Topology.
    pub primitive: PrimitiveType,
    /// First index.
    pub first_index: u32,
    /// Number of indices.
    pub index_count: u32,
    /// Value added to every index.
    pub base_vertex: u32,
    /// Material id.
    pub material: u32,
}

/// Axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb3 {
    /// Minimum corner.
    pub min: [f32; 3],
    /// Maximum corner.
    pub max: [f32; 3],
}

impl Aabb3 {
    /// Empty box (min > max).
    pub const EMPTY: Self = Self {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    /// True when no point has been added.
    pub fn is_empty(&self) -> bool {
        (0..3).any(|i| self.min[i] > self.max[i])
    }

    /// Grow to include `p`.
    pub fn expand(&mut self, p: [f32; 3]) {
        for ((mn, mx), v) in self
            .min
            .iter_mut()
            .zip(self.max.iter_mut())
            .zip(p.iter())
        {
            if *v < *mn {
                *mn = *v;
            }
            if *v > *mx {
                *mx = *v;
            }
        }
    }

    /// Box containing all points.
    pub fn from_points(points: &[[f32; 3]]) -> Self {
        let mut b = Self::EMPTY;
        for p in points {
            b.expand(*p);
        }
        b
    }

    /// Union with another box.
    pub fn merge(&mut self, other: &Aabb3) {
        if other.is_empty() {
            return;
        }
        self.expand(other.min);
        self.expand(other.max);
    }

    /// Centre point.
    pub fn center(&self) -> [f32; 3] {
        std::array::from_fn(|i| (self.min[i] + self.max[i]) * 0.5)
    }

    /// Size along each axis.
    pub fn extent(&self) -> [f32; 3] {
        std::array::from_fn(|i| self.max[i] - self.min[i])
    }

    /// Inclusive containment test.
    pub fn contains(&self, p: [f32; 3]) -> bool {
        (0..3).all(|i| p[i] >= self.min[i] && p[i] <= self.max[i])
    }

    /// Minimum corner as a `Vec3`.
    pub fn min_vec(&self) -> Vec3 {
        Vec3::from_array(self.min)
    }

    /// Maximum corner as a `Vec3`.
    pub fn max_vec(&self) -> Vec3 {
        Vec3::from_array(self.max)
    }
}

impl Default for Aabb3 {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Complete mesh: vertices, indices, sub-meshes.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    /// Vertices.
    pub vertices: VertexBuffer,
    /// Indices.
    pub indices: IndexBuffer,
    /// Draw ranges.
    pub submeshes: Vec<SubMesh>,
}

impl MeshData {
    /// Check that all sub-meshes and indices are in range.
    pub fn validate(&self) -> Result<()> {
        if self.vertices.format().find(ElementUsage::Position, 0).is_none() {
            return Err(Error::MissingElement);
        }
        let vcount = self.vertices.vertex_count() as u64;
        let icount = self.indices.len();
        for sm in &self.submeshes {
            let first = sm.first_index as usize;
            let end = first + sm.index_count as usize;
            if end > icount {
                return Err(Error::IndexOutOfRange {
                    index: end,
                    len: icount,
                });
            }
            if !sm.primitive.is_valid_count(sm.index_count as usize) {
                return Err(Error::Invalid("index count invalid for primitive"));
            }
            for i in first..end {
                let idx = self.indices.get(i).ok_or(Error::IndexOutOfRange {
                    index: i,
                    len: icount,
                })?;
                let v = u64::from(idx) + u64::from(sm.base_vertex);
                if v >= vcount {
                    return Err(Error::IndexOutOfRange {
                        index: usize::try_from(v).unwrap_or(usize::MAX),
                        len: vcount as usize,
                    });
                }
            }
        }
        Ok(())
    }

    /// Bounding box of all vertex positions.
    pub fn compute_aabb(&self) -> Result<Aabb3> {
        let mut b = Aabb3::EMPTY;
        for v in 0..self.vertices.vertex_count() {
            let p = self.vertices.position(v)?;
            if p.iter().any(|c| !c.is_finite()) {
                return Err(Error::NonFinite);
            }
            b.expand(p);
        }
        Ok(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad() -> MeshData {
        MeshData {
            vertices: VertexBuffer::from_positions(&[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 2.0, 0.0],
                [0.0, 2.0, -1.0],
            ]),
            indices: IndexBuffer::U16(vec![0, 1, 2, 0, 2, 3]),
            submeshes: vec![SubMesh {
                primitive: PrimitiveType::TriangleList,
                first_index: 0,
                index_count: 6,
                base_vertex: 0,
                material: 0,
            }],
        }
    }

    #[test]
    fn element_sizes() {
        assert_eq!(ElementType::Float3.size(), 12);
        assert_eq!(ElementType::UByte4Norm.size(), 4);
        assert_eq!(ElementType::Float1.size(), 4);
    }

    #[test]
    fn packed_format_offsets() {
        let f = VertexFormat::packed(&[
            (ElementUsage::Position, 0, ElementType::Float3),
            (ElementUsage::Normal, 0, ElementType::Float3),
            (ElementUsage::TexCoord, 0, ElementType::Float2),
        ])
        .unwrap();
        assert_eq!(f.stride(), 32);
        assert_eq!(f.find(ElementUsage::TexCoord, 0).unwrap().offset, 24);
        assert!(f.find(ElementUsage::TexCoord, 1).is_none());
    }

    #[test]
    fn format_rejects_bad() {
        assert!(VertexFormat::new(vec![], 0).is_err());
        let e = VertexElement {
            usage: ElementUsage::Position,
            usage_index: 0,
            ty: ElementType::Float3,
            offset: 4,
        };
        assert!(VertexFormat::new(vec![e], 12).is_err());
        let e2 = VertexElement { offset: 0, ..e };
        assert!(VertexFormat::new(vec![e2, e2], 12).is_err());
    }

    #[test]
    fn vertex_buffer_validates_size() {
        let f = VertexFormat::packed(&[(ElementUsage::Position, 0, ElementType::Float3)]).unwrap();
        assert!(VertexBuffer::new(f.clone(), vec![0; 13]).is_err());
        let vb = VertexBuffer::new(f, vec![0; 24]).unwrap();
        assert_eq!(vb.vertex_count(), 2);
    }

    #[test]
    fn read_positions() {
        let m = quad();
        assert_eq!(m.vertices.vertex_count(), 4);
        assert_eq!(m.vertices.position(2).unwrap(), [1.0, 2.0, 0.0]);
        assert!(matches!(
            m.vertices.position(4),
            Err(Error::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn read_missing_element() {
        let m = quad();
        assert_eq!(
            m.vertices
                .read_element(0, ElementUsage::Normal, 0)
                .unwrap_err(),
            Error::MissingElement
        );
    }

    #[test]
    fn read_byte_elements() {
        let f = VertexFormat::packed(&[
            (ElementUsage::BlendIndices, 0, ElementType::UByte4),
            (ElementUsage::Color, 0, ElementType::UByte4Norm),
        ])
        .unwrap();
        let vb = VertexBuffer::new(f, vec![1, 2, 3, 4, 255, 0, 51, 255]).unwrap();
        assert_eq!(
            vb.read_u8x4(0, ElementUsage::BlendIndices, 0).unwrap(),
            [1, 2, 3, 4]
        );
        assert_eq!(
            vb.read_element(0, ElementUsage::BlendIndices, 0).unwrap(),
            [1.0, 2.0, 3.0, 4.0]
        );
        let c = vb.read_element(0, ElementUsage::Color, 0).unwrap();
        assert_eq!(c[0], 1.0);
        assert_eq!(c[1], 0.0);
        assert!((c[2] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn read_u8x4_rejects_float() {
        let m = quad();
        assert!(m.vertices.read_u8x4(0, ElementUsage::Position, 0).is_err());
    }

    #[test]
    fn index_buffer_basics() {
        let ib = IndexBuffer::U32(vec![3, 9, 1]);
        assert_eq!(ib.len(), 3);
        assert_eq!(ib.get(1), Some(9));
        assert_eq!(ib.get(3), None);
        assert_eq!(ib.max_index(), Some(9));
        assert_eq!(ib.width(), 4);
        assert!(IndexBuffer::U16(vec![]).is_empty());
        assert_eq!(IndexBuffer::U16(vec![]).max_index(), None);
    }

    #[test]
    fn index_bytes_round_trip() {
        let a = IndexBuffer::U16(vec![1, 2, 65535]);
        assert_eq!(IndexBuffer::from_bytes(false, &a.to_bytes()).unwrap(), a);
        let b = IndexBuffer::U32(vec![1, 70000]);
        assert_eq!(IndexBuffer::from_bytes(true, &b.to_bytes()).unwrap(), b);
        assert!(IndexBuffer::from_bytes(true, &[1, 2, 3]).is_err());
        assert!(IndexBuffer::from_bytes(false, &[1]).is_err());
    }

    #[test]
    fn primitive_counts() {
        assert!(PrimitiveType::TriangleList.is_valid_count(6));
        assert!(!PrimitiveType::TriangleList.is_valid_count(4));
        assert!(!PrimitiveType::TriangleStrip.is_valid_count(2));
        assert!(PrimitiveType::TriangleStrip.is_valid_count(0));
        assert_eq!(PrimitiveType::TriangleStrip.primitive_count(5), 3);
        assert_eq!(PrimitiveType::TriangleStrip.primitive_count(1), 0);
        assert_eq!(PrimitiveType::LineList.primitive_count(6), 3);
        assert_eq!(PrimitiveType::PointList.primitive_count(6), 6);
        assert!(!PrimitiveType::LineList.is_valid_count(3));
    }

    #[test]
    fn aabb_empty_and_expand() {
        let mut b = Aabb3::default();
        assert!(b.is_empty());
        b.expand([1.0, 2.0, 3.0]);
        assert!(!b.is_empty());
        assert_eq!(b.min, b.max);
        b.expand([-1.0, 5.0, 3.0]);
        assert_eq!(b.min, [-1.0, 2.0, 3.0]);
        assert_eq!(b.max, [1.0, 5.0, 3.0]);
        assert_eq!(b.center(), [0.0, 3.5, 3.0]);
        assert_eq!(b.extent(), [2.0, 3.0, 0.0]);
        assert!(b.contains([0.0, 3.0, 3.0]));
        assert!(!b.contains([2.0, 3.0, 3.0]));
    }

    #[test]
    fn aabb_merge() {
        let mut a = Aabb3::from_points(&[[0.0; 3], [1.0; 3]]);
        let b = Aabb3::from_points(&[[-2.0, 0.5, 0.5]]);
        a.merge(&b);
        assert_eq!(a.min, [-2.0, 0.0, 0.0]);
        let before = a;
        a.merge(&Aabb3::EMPTY);
        assert_eq!(a, before);
        assert_eq!(a.min_vec().to_array(), a.min);
        assert_eq!(a.max_vec().to_array(), a.max);
    }

    #[test]
    fn mesh_validates_ok_and_aabb() {
        let m = quad();
        m.validate().unwrap();
        let b = m.compute_aabb().unwrap();
        assert_eq!(b.min, [0.0, 0.0, -1.0]);
        assert_eq!(b.max, [1.0, 2.0, 0.0]);
    }

    #[test]
    fn mesh_rejects_out_of_range() {
        let mut m = quad();
        m.indices = IndexBuffer::U16(vec![0, 1, 9, 0, 2, 3]);
        assert!(matches!(m.validate(), Err(Error::IndexOutOfRange { .. })));
        let mut m = quad();
        m.submeshes[0].index_count = 7;
        assert!(m.validate().is_err());
        let mut m = quad();
        m.submeshes[0].index_count = 4;
        assert!(m.validate().is_err());
        let mut m = quad();
        m.submeshes[0].base_vertex = 2;
        assert!(m.validate().is_err());
    }

    #[test]
    fn mesh_requires_position() {
        let f = VertexFormat::packed(&[(ElementUsage::Normal, 0, ElementType::Float3)]).unwrap();
        let m = MeshData {
            vertices: VertexBuffer::new(f, vec![0; 12]).unwrap(),
            indices: IndexBuffer::U16(vec![]),
            submeshes: vec![],
        };
        assert_eq!(m.validate().unwrap_err(), Error::MissingElement);
    }

    #[test]
    fn aabb_rejects_nan() {
        let m = MeshData {
            vertices: VertexBuffer::from_positions(&[[f32::NAN, 0.0, 0.0]]),
            indices: IndexBuffer::U16(vec![]),
            submeshes: vec![],
        };
        assert_eq!(m.compute_aabb().unwrap_err(), Error::NonFinite);
    }

    #[test]
    fn empty_mesh_aabb_is_empty() {
        let m = MeshData {
            vertices: VertexBuffer::from_positions(&[]),
            indices: IndexBuffer::U32(vec![]),
            submeshes: vec![],
        };
        m.validate().unwrap();
        assert!(m.compute_aabb().unwrap().is_empty());
    }
}
