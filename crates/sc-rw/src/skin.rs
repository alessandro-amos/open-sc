//! Skin matrix palette and CPU vertex skinning.
//!
//! The palette stores, per bone, the matrix `inverse_bind * world` (row-vector
//! convention, i.e. `world * inv_bind` in column-vector notation) transposed
//! into a 3×4 layout: `palette[r] = [M[0][r], M[1][r], M[2][r], M[3][r]]`.
//! A point is then transformed as `p'_r = row_r · (x, y, z, 1)`.

use crate::geometry::{ElementUsage, VertexBuffer};
use crate::skeleton::{Skeleton, mat4_mul};
use crate::{Error, Result};
use sc_math::fp::{addss, mulss};
use sc_math::{Mat4, Mxcsr};

/// One 3×4 transposed bone matrix.
pub type SkinMatrix = [[f32; 4]; 3];

/// Array of 3×4 bone matrices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SkinMatrixPalette {
    matrices: Vec<SkinMatrix>,
}

const IDENT_3X4: SkinMatrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

fn mul(a: f32, b: f32) -> f32 {
    mulss(a, b, Mxcsr::DEFAULT)
}

fn add(a: f32, b: f32) -> f32 {
    addss(a, b, Mxcsr::DEFAULT)
}

/// Transpose a 4×4 row-vector matrix into the 3×4 palette layout.
pub fn to_skin_matrix(m: &Mat4) -> SkinMatrix {
    let a = m.to_array();
    std::array::from_fn(|r| std::array::from_fn(|c| a[c][r]))
}

fn transform_point(m: &SkinMatrix, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| {
        let row = &m[r];
        add(
            add(add(mul(row[0], p[0]), mul(row[1], p[1])), mul(row[2], p[2])),
            row[3],
        )
    })
}

fn transform_dir(m: &SkinMatrix, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| {
        let row = &m[r];
        add(add(mul(row[0], p[0]), mul(row[1], p[1])), mul(row[2], p[2]))
    })
}

impl SkinMatrixPalette {
    /// Palette of `count` identity matrices.
    pub fn new(count: usize) -> Self {
        Self {
            matrices: vec![IDENT_3X4; count],
        }
    }

    /// Number of matrices.
    pub fn len(&self) -> usize {
        self.matrices.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.matrices.is_empty()
    }

    /// Matrix for bone `i`.
    pub fn get(&self, i: usize) -> Result<&SkinMatrix> {
        self.matrices.get(i).ok_or(Error::IndexOutOfRange {
            index: i,
            len: self.matrices.len(),
        })
    }

    /// All matrices.
    pub fn matrices(&self) -> &[SkinMatrix] {
        &self.matrices
    }

    /// Serialise as little-endian f32, 12 floats per bone.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.matrices
            .iter()
            .flat_map(|m| m.iter().flatten())
            .flat_map(|f| f.to_le_bytes())
            .collect()
    }
}

/// Fill `palette` with `inv_bind[i] * world[i]` transposed to 3×4.
pub fn skin_update_matrix_array(
    world: &[Mat4],
    inverse_bind: &[Mat4],
    palette: &mut SkinMatrixPalette,
) -> Result<()> {
    if world.len() != inverse_bind.len() {
        return Err(Error::LengthMismatch {
            expected: inverse_bind.len(),
            got: world.len(),
        });
    }
    palette.matrices.clear();
    palette.matrices.extend(
        world
            .iter()
            .zip(inverse_bind.iter())
            .map(|(w, ib)| to_skin_matrix(&mat4_mul(ib, w))),
    );
    Ok(())
}

/// Build a palette for a skeleton from animated local transforms.
pub fn skin_update_from_skeleton(
    skeleton: &Skeleton,
    locals: &[Mat4],
    palette: &mut SkinMatrixPalette,
) -> Result<()> {
    let world = skeleton.evaluate_world(locals)?;
    skin_update_matrix_array(&world, &skeleton.inverse_bind_matrices(), palette)
}

fn blend(
    palette: &SkinMatrixPalette,
    indices: [u8; 4],
    weights: [f32; 4],
    p: [f32; 3],
    f: fn(&SkinMatrix, [f32; 3]) -> [f32; 3],
) -> Result<[f32; 3]> {
    let mut acc = [0.0f32; 3];
    for (idx, w) in indices.iter().zip(weights.iter()) {
        if *w == 0.0 {
            continue;
        }
        let m = palette.get(usize::from(*idx))?;
        let t = f(m, p);
        for (a, v) in acc.iter_mut().zip(t.iter()) {
            *a = add(*a, mul(*w, *v));
        }
    }
    Ok(acc)
}

/// Skin one position with up to four weighted bones. Zero-weight slots are
/// ignored; if all weights are zero the result is the zero vector.
pub fn skin_vertex(
    palette: &SkinMatrixPalette,
    position: [f32; 3],
    indices: [u8; 4],
    weights: [f32; 4],
) -> Result<[f32; 3]> {
    blend(palette, indices, weights, position, transform_point)
}

/// Skin one direction (normal) – translation is ignored, no renormalisation.
pub fn skin_normal(
    palette: &SkinMatrixPalette,
    normal: [f32; 3],
    indices: [u8; 4],
    weights: [f32; 4],
) -> Result<[f32; 3]> {
    blend(palette, indices, weights, normal, transform_dir)
}

/// Skin parallel arrays of positions, bone indices and weights.
pub fn skin_vertices(
    palette: &SkinMatrixPalette,
    positions: &[[f32; 3]],
    indices: &[[u8; 4]],
    weights: &[[f32; 4]],
) -> Result<Vec<[f32; 3]>> {
    if indices.len() != positions.len() {
        return Err(Error::LengthMismatch {
            expected: positions.len(),
            got: indices.len(),
        });
    }
    if weights.len() != positions.len() {
        return Err(Error::LengthMismatch {
            expected: positions.len(),
            got: weights.len(),
        });
    }
    positions
        .iter()
        .zip(indices.iter())
        .zip(weights.iter())
        .map(|((p, i), w)| skin_vertex(palette, *p, *i, *w))
        .collect()
}

/// Skin every vertex of a buffer containing Position, BlendIndices and
/// BlendWeights elements.
pub fn skin_vertex_buffer(
    palette: &SkinMatrixPalette,
    vb: &VertexBuffer,
) -> Result<Vec<[f32; 3]>> {
    let mut out = Vec::with_capacity(vb.vertex_count());
    for v in 0..vb.vertex_count() {
        let p = vb.position(v)?;
        let idx = vb.read_u8x4(v, ElementUsage::BlendIndices, 0)?;
        let w = vb.read_element(v, ElementUsage::BlendWeights, 0)?;
        out.push(skin_vertex(palette, p, idx, w)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{ElementType, VertexFormat};

    fn trans(x: f32, y: f32, z: f32) -> Mat4 {
        Mat4::from_array([
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [x, y, z, 1.0],
        ])
    }

    fn palette_of(ms: &[Mat4]) -> SkinMatrixPalette {
        let ident = vec![Mat4::IDENTITY; ms.len()];
        let mut p = SkinMatrixPalette::default();
        skin_update_matrix_array(ms, &ident, &mut p).unwrap();
        p
    }

    #[test]
    fn transposed_layout() {
        let m = to_skin_matrix(&trans(1.0, 2.0, 3.0));
        assert_eq!(m[0], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(m[1], [0.0, 1.0, 0.0, 2.0]);
        assert_eq!(m[2], [0.0, 0.0, 1.0, 3.0]);
    }

    #[test]
    fn identity_palette() {
        let p = SkinMatrixPalette::new(3);
        assert_eq!(p.len(), 3);
        assert!(!p.is_empty());
        assert_eq!(p.get(2).unwrap(), &IDENT_3X4);
        assert!(p.get(3).is_err());
        assert_eq!(p.matrices().len(), 3);
    }

    #[test]
    fn update_length_mismatch() {
        let mut p = SkinMatrixPalette::default();
        assert!(matches!(
            skin_update_matrix_array(&[Mat4::IDENTITY], &[], &mut p),
            Err(Error::LengthMismatch { .. })
        ));
    }

    #[test]
    fn update_replaces_previous_contents() {
        let mut p = SkinMatrixPalette::new(5);
        skin_update_matrix_array(&[], &[], &mut p).unwrap();
        assert!(p.is_empty());
    }

    #[test]
    fn palette_is_invbind_then_world() {
        let mut p = SkinMatrixPalette::default();
        skin_update_matrix_array(
            &[trans(0.0, 2.0, 0.0)],
            &[trans(0.0, -1.0, 0.0)],
            &mut p,
        )
        .unwrap();
        assert_eq!(p.get(0).unwrap()[1][3], 1.0);
    }

    #[test]
    fn bytes_length() {
        let p = SkinMatrixPalette::new(2);
        let b = p.to_bytes();
        assert_eq!(b.len(), 2 * 12 * 4);
        assert_eq!(&b[0..4], &1.0f32.to_le_bytes());
    }

    #[test]
    fn single_bone_translation() {
        let p = palette_of(&[trans(1.0, 2.0, 3.0)]);
        let r = skin_vertex(&p, [1.0, 1.0, 1.0], [0, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(r, [2.0, 3.0, 4.0]);
    }

    #[test]
    fn two_bone_blend_midpoint() {
        let p = palette_of(&[trans(2.0, 0.0, 0.0), trans(0.0, 4.0, 0.0)]);
        let r = skin_vertex(&p, [0.0; 3], [0, 1, 0, 0], [0.5, 0.5, 0.0, 0.0]).unwrap();
        assert_eq!(r, [1.0, 2.0, 0.0]);
    }

    #[test]
    fn four_bone_blend() {
        let p = palette_of(&[
            trans(4.0, 0.0, 0.0),
            trans(0.0, 4.0, 0.0),
            trans(0.0, 0.0, 4.0),
            trans(4.0, 4.0, 4.0),
        ]);
        let r = skin_vertex(&p, [0.0; 3], [0, 1, 2, 3], [0.25; 4]).unwrap();
        assert_eq!(r, [2.0, 2.0, 2.0]);
    }

    #[test]
    fn zero_weight_ignores_bad_index() {
        let p = palette_of(&[trans(1.0, 0.0, 0.0)]);
        let r = skin_vertex(&p, [0.0; 3], [0, 200, 0, 0], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(r, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn nonzero_weight_bad_index_errors() {
        let p = palette_of(&[trans(1.0, 0.0, 0.0)]);
        assert!(matches!(
            skin_vertex(&p, [0.0; 3], [5, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]),
            Err(Error::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn all_zero_weights_give_zero() {
        let p = palette_of(&[trans(1.0, 0.0, 0.0)]);
        assert_eq!(skin_vertex(&p, [3.0; 3], [0; 4], [0.0; 4]).unwrap(), [0.0; 3]);
    }

    #[test]
    fn normals_ignore_translation() {
        let p = palette_of(&[trans(9.0, 9.0, 9.0)]);
        let n = skin_normal(&p, [0.0, 1.0, 0.0], [0; 4], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(n, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn rotation_about_z() {
        // 90 degrees about Z in row-vector convention: x -> y.
        let rot = Mat4::from_array([
            [0.0, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]);
        let p = palette_of(&[rot]);
        let r = skin_vertex(&p, [1.0, 0.0, 0.0], [0; 4], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(r, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn skin_vertices_arrays_and_mismatch() {
        let p = palette_of(&[trans(1.0, 0.0, 0.0)]);
        let out = skin_vertices(
            &p,
            &[[0.0; 3], [1.0; 3]],
            &[[0; 4], [0; 4]],
            &[[1.0, 0.0, 0.0, 0.0]; 2],
        )
        .unwrap();
        assert_eq!(out, vec![[1.0, 0.0, 0.0], [2.0, 1.0, 1.0]]);
        assert!(skin_vertices(&p, &[[0.0; 3]], &[], &[[0.0; 4]]).is_err());
        assert!(skin_vertices(&p, &[[0.0; 3]], &[[0; 4]], &[]).is_err());
        assert!(skin_vertices(&p, &[], &[], &[]).unwrap().is_empty());
    }

    #[test]
    fn skeleton_end_to_end() {
        let sk = Skeleton::from_bind_pose(&[
            ("root", None, trans(0.0, 0.0, 0.0)),
            ("child", Some(0), trans(0.0, 1.0, 0.0)),
        ])
        .unwrap();
        let mut pal = SkinMatrixPalette::default();
        // Bind pose gives identity palette.
        let bind: Vec<Mat4> = sk.bones().iter().map(|b| b.local_bind).collect();
        skin_update_from_skeleton(&sk, &bind, &mut pal).unwrap();
        let r = skin_vertex(&pal, [1.0, 1.0, 0.0], [1, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(r, [1.0, 1.0, 0.0]);
        // Move child up by one more unit.
        let posed = vec![trans(0.0, 0.0, 0.0), trans(0.0, 2.0, 0.0)];
        skin_update_from_skeleton(&sk, &posed, &mut pal).unwrap();
        let r = skin_vertex(&pal, [1.0, 1.0, 0.0], [1, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(r, [1.0, 2.0, 0.0]);
    }

    #[test]
    fn skin_vertex_buffer_works() {
        let f = VertexFormat::packed(&[
            (ElementUsage::Position, 0, ElementType::Float3),
            (ElementUsage::BlendIndices, 0, ElementType::UByte4),
            (ElementUsage::BlendWeights, 0, ElementType::Float4),
        ])
        .unwrap();
        let mut data = Vec::new();
        for c in [1.0f32, 0.0, 0.0] {
            data.extend_from_slice(&c.to_le_bytes());
        }
        data.extend_from_slice(&[1, 0, 0, 0]);
        for c in [1.0f32, 0.0, 0.0, 0.0] {
            data.extend_from_slice(&c.to_le_bytes());
        }
        let vb = VertexBuffer::new(f, data).unwrap();
        let p = palette_of(&[Mat4::IDENTITY, trans(0.0, 5.0, 0.0)]);
        let out = skin_vertex_buffer(&p, &vb).unwrap();
        assert_eq!(out, vec![[1.0, 5.0, 0.0]]);
    }

    #[test]
    fn skin_vertex_buffer_missing_weights() {
        let vb = VertexBuffer::from_positions(&[[0.0; 3]]);
        let p = SkinMatrixPalette::new(1);
        assert_eq!(
            skin_vertex_buffer(&p, &vb).unwrap_err(),
            Error::MissingElement
        );
    }

    #[test]
    fn nan_propagates() {
        let p = palette_of(&[Mat4::IDENTITY]);
        let r = skin_vertex(&p, [f32::NAN, 0.0, 0.0], [0; 4], [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert!(r[0].is_nan());
    }
}
