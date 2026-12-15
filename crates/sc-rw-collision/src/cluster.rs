//! Clustered meshes with quantized vertices (RW4 collision-arena style).

use crate::kdtree::TriangleMeshVolume;
use crate::query::ray_triangle;
use crate::volume::Aabb;
use crate::{Error, Result, V3, is_finite3};
use std::collections::BTreeMap;

/// One cluster: a small group of triangles sharing quantized vertices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cluster {
    /// Quantized origin added to each vertex offset.
    pub origin: [i32; 3],
    /// First vertex in the shared vertex array.
    pub first_vertex: u32,
    /// Number of vertices (<= 256).
    pub vertex_count: u32,
    /// First triangle in the shared triangle array.
    pub first_tri: u32,
    /// Number of triangles.
    pub tri_count: u32,
}

/// Mesh stored as quantized clusters.
#[derive(Clone, Debug, PartialEq)]
pub struct ClusteredMesh {
    granularity: f32,
    clusters: Vec<Cluster>,
    vertices: Vec<[i16; 3]>,
    triangles: Vec<[u8; 3]>,
}

const HEADER_BYTES: usize = 16;

impl ClusteredMesh {
    /// Quantizes and clusters a triangle list.
    pub fn from_triangles(
        verts: &[V3],
        tris: &[[u32; 3]],
        granularity: f32,
        max_tris: usize,
    ) -> Result<Self> {
        if !(granularity.is_finite() && granularity > 0.0) {
            return Err(Error::Invalid("granularity must be positive and finite"));
        }
        if max_tris == 0 {
            return Err(Error::Invalid("max_tris must be >= 1"));
        }
        if verts.iter().any(|&v| !is_finite3(v)) {
            return Err(Error::NonFinite);
        }
        for t in tris {
            for &i in t {
                if i as usize >= verts.len() {
                    return Err(Error::IndexOutOfRange { index: i as usize, len: verts.len() });
                }
            }
        }
        let mut mesh = ClusteredMesh {
            granularity,
            clusters: Vec::new(),
            vertices: Vec::new(),
            triangles: Vec::new(),
        };
        let mut map: BTreeMap<u32, u8> = BTreeMap::new();
        let mut order: Vec<u32> = Vec::new();
        let mut local: Vec<[u8; 3]> = Vec::new();
        for t in tris {
            let mut fresh: Vec<u32> = t.iter().copied().filter(|i| !map.contains_key(i)).collect();
            fresh.sort_unstable();
            fresh.dedup();
            if !local.is_empty() && (local.len() >= max_tris || map.len() + fresh.len() > 256) {
                mesh.flush(verts, &order, &local)?;
                map.clear();
                order.clear();
                local.clear();
            }
            let mut lt = [0u8; 3];
            for (k, &i) in t.iter().enumerate() {
                let next = order.len();
                let l = *map.entry(i).or_insert(next as u8);
                if l as usize == next {
                    order.push(i);
                }
                lt[k] = l;
            }
            local.push(lt);
        }
        if !local.is_empty() {
            mesh.flush(verts, &order, &local)?;
        }
        Ok(mesh)
    }

    fn flush(&mut self, src: &[V3], order: &[u32], local: &[[u8; 3]]) -> Result<()> {
        let g = self.granularity;
        let q: Vec<[i32; 3]> = order
            .iter()
            .map(|&i| {
                let v = src[i as usize];
                [
                    (v[0] / g).round() as i32,
                    (v[1] / g).round() as i32,
                    (v[2] / g).round() as i32,
                ]
            })
            .collect();
        let mut origin = [i32::MAX; 3];
        for p in &q {
            for (k, &c) in p.iter().enumerate() {
                origin[k] = origin[k].min(c);
            }
        }
        let first_vertex = self.vertices.len() as u32;
        let mut packed = Vec::with_capacity(q.len());
        for p in &q {
            let mut o = [0i16; 3];
            for k in 0..3 {
                let off = i64::from(p[k]) - i64::from(origin[k]);
                o[k] = i16::try_from(off).map_err(|_| Error::Invalid("cluster extent exceeds i16"))?;
            }
            packed.push(o);
        }
        self.clusters.push(Cluster {
            origin,
            first_vertex,
            vertex_count: q.len() as u32,
            first_tri: self.triangles.len() as u32,
            tri_count: local.len() as u32,
        });
        self.vertices.extend(packed);
        self.triangles.extend_from_slice(local);
        Ok(())
    }

    /// Quantization step.
    pub fn granularity(&self) -> f32 {
        self.granularity
    }
    /// Clusters.
    pub fn clusters(&self) -> &[Cluster] {
        &self.clusters
    }
    /// Total triangle count.
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Decompressed vertex `i` of cluster `ci`.
    pub fn vertex(&self, ci: usize, i: usize) -> Option<V3> {
        let c = self.clusters.get(ci)?;
        if i >= c.vertex_count as usize {
            return None;
        }
        let q = self.vertices.get(c.first_vertex as usize + i)?;
        let g = self.granularity;
        Some([
            (c.origin[0] + i32::from(q[0])) as f32 * g,
            (c.origin[1] + i32::from(q[1])) as f32 * g,
            (c.origin[2] + i32::from(q[2])) as f32 * g,
        ])
    }

    /// Decompressed triangle `ti` of cluster `ci`.
    pub fn triangle(&self, ci: usize, ti: usize) -> Option<[V3; 3]> {
        let c = self.clusters.get(ci)?;
        if ti >= c.tri_count as usize {
            return None;
        }
        let t = self.triangles.get(c.first_tri as usize + ti)?;
        Some([
            self.vertex(ci, t[0] as usize)?,
            self.vertex(ci, t[1] as usize)?,
            self.vertex(ci, t[2] as usize)?,
        ])
    }

    /// Bounds of cluster `ci`.
    pub fn cluster_bbox(&self, ci: usize) -> Aabb {
        let mut b = Aabb::EMPTY;
        if let Some(c) = self.clusters.get(ci) {
            for i in 0..c.vertex_count as usize {
                if let Some(v) = self.vertex(ci, i) {
                    b.expand(v);
                }
            }
        }
        b
    }

    /// `(cluster, triangle)` pairs whose triangle bounds overlap `q`.
    pub fn query_aabb(&self, q: &Aabb) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for ci in 0..self.clusters.len() {
            if !self.cluster_bbox(ci).overlaps(q) {
                continue;
            }
            for ti in 0..self.clusters[ci].tri_count as usize {
                if let Some(t) = self.triangle(ci, ti)
                    && Aabb::from_points(&t).overlaps(q)
                {
                    out.push((ci, ti));
                }
            }
        }
        out
    }

    /// Closest ray hit: `(t, cluster, triangle)`.
    pub fn raycast(&self, o: V3, d: V3, tmax: f32) -> Option<(f32, usize, usize)> {
        let mut best: Option<(f32, usize, usize)> = None;
        for ci in 0..self.clusters.len() {
            if crate::query::ray_aabb(o, d, &self.cluster_bbox(ci).inflated(1e-4), tmax).is_none() {
                continue;
            }
            for ti in 0..self.clusters[ci].tri_count as usize {
                let Some(t) = self.triangle(ci, ti) else { continue };
                if let Some(h) = ray_triangle(o, d, &t, tmax)
                    && best.is_none_or(|(b, _, _)| h < b)
                {
                    best = Some((h, ci, ti));
                }
            }
        }
        best
    }

    /// Expands into a KD-tree mesh volume (vertices duplicated per cluster).
    pub fn to_mesh_volume(&self) -> Result<TriangleMeshVolume> {
        let mut v = Vec::new();
        let mut t = Vec::new();
        for ci in 0..self.clusters.len() {
            for ti in 0..self.clusters[ci].tri_count as usize {
                let tri = self.triangle(ci, ti).ok_or(Error::Invalid("bad triangle"))?;
                let base = v.len() as u32;
                v.extend_from_slice(&tri);
                t.push([base, base + 1, base + 2]);
            }
        }
        TriangleMeshVolume::new(v, t)
    }

    /// Serializes to a little-endian byte blob.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&self.granularity.to_le_bytes());
        b.extend_from_slice(&(self.clusters.len() as u32).to_le_bytes());
        b.extend_from_slice(&(self.vertices.len() as u32).to_le_bytes());
        b.extend_from_slice(&(self.triangles.len() as u32).to_le_bytes());
        for c in &self.clusters {
            for o in c.origin {
                b.extend_from_slice(&o.to_le_bytes());
            }
            for x in [c.first_vertex, c.vertex_count, c.first_tri, c.tri_count] {
                b.extend_from_slice(&x.to_le_bytes());
            }
        }
        for v in &self.vertices {
            for c in v {
                b.extend_from_slice(&c.to_le_bytes());
            }
        }
        for t in &self.triangles {
            b.extend_from_slice(t);
        }
        b
    }

    /// Parses and validates a blob produced by `to_bytes`.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        let mut r = Reader { data, pos: 0 };
        let granularity = f32::from_le_bytes(r.arr()?);
        if !(granularity.is_finite() && granularity > 0.0) {
            return Err(Error::Invalid("bad granularity"));
        }
        let nc = u32::from_le_bytes(r.arr()?) as usize;
        let nv = u32::from_le_bytes(r.arr()?) as usize;
        let nt = u32::from_le_bytes(r.arr()?) as usize;
        let mut clusters = Vec::new();
        for _ in 0..nc {
            let origin = [
                i32::from_le_bytes(r.arr()?),
                i32::from_le_bytes(r.arr()?),
                i32::from_le_bytes(r.arr()?),
            ];
            clusters.push(Cluster {
                origin,
                first_vertex: u32::from_le_bytes(r.arr()?),
                vertex_count: u32::from_le_bytes(r.arr()?),
                first_tri: u32::from_le_bytes(r.arr()?),
                tri_count: u32::from_le_bytes(r.arr()?),
            });
        }
        let mut vertices = Vec::new();
        for _ in 0..nv {
            vertices.push([
                i16::from_le_bytes(r.arr()?),
                i16::from_le_bytes(r.arr()?),
                i16::from_le_bytes(r.arr()?),
            ]);
        }
        let mut triangles = Vec::new();
        for _ in 0..nt {
            triangles.push(r.arr::<3>()?);
        }
        for c in &clusters {
            let v_end = u64::from(c.first_vertex) + u64::from(c.vertex_count);
            let t_end = u64::from(c.first_tri) + u64::from(c.tri_count);
            if v_end > nv as u64 || t_end > nt as u64 || c.vertex_count > 256 {
                return Err(Error::Invalid("cluster range out of bounds"));
            }
            let s = c.first_tri as usize;
            for t in &triangles[s..s + c.tri_count as usize] {
                if t.iter().any(|&i| u32::from(i) >= c.vertex_count) {
                    return Err(Error::Invalid("triangle vertex index out of cluster"));
                }
            }
        }
        Ok(ClusteredMesh { granularity, clusters, vertices, triangles })
    }

    /// Size of the fixed header in bytes.
    pub const fn header_size() -> usize {
        HEADER_BYTES
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn arr<const N: usize>(&mut self) -> Result<[u8; N]> {
        let end = self.pos.checked_add(N).ok_or(Error::Invalid("offset overflow"))?;
        if end > self.data.len() {
            return Err(Error::Truncated { needed: end, got: self.data.len() });
        }
        let mut a = [0u8; N];
        a.copy_from_slice(&self.data[self.pos..end]);
        self.pos = end;
        Ok(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(n: usize) -> (Vec<V3>, Vec<[u32; 3]>) {
        let mut v = Vec::new();
        for z in 0..=n {
            for x in 0..=n {
                v.push([x as f32 * 0.5, 0.0, z as f32 * 0.5]);
            }
        }
        let w = (n + 1) as u32;
        let mut t = Vec::new();
        for z in 0..n as u32 {
            for x in 0..n as u32 {
                let a = z * w + x;
                t.push([a, a + 1, a + w]);
                t.push([a + 1, a + w + 1, a + w]);
            }
        }
        (v, t)
    }

    #[test]
    fn builds_multiple_clusters() {
        let (v, t) = grid(8);
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 16).unwrap();
        assert_eq!(m.triangle_count(), 128);
        assert_eq!(m.clusters().len(), 8);
        assert!(m.clusters().iter().all(|c| c.tri_count <= 16 && c.vertex_count <= 256));
    }

    #[test]
    fn quantization_error_bounded() {
        let v = vec![[0.123, 4.567, -8.9], [1.0, 2.0, 3.0], [0.5, 0.5, 0.5]];
        let m = ClusteredMesh::from_triangles(&v, &[[0, 1, 2]], 0.01, 8).unwrap();
        let tri = m.triangle(0, 0).unwrap();
        for k in 0..3 {
            for a in 0..3 {
                assert!((tri[k][a] - v[k][a]).abs() <= 0.005 + 1e-4);
            }
        }
    }

    #[test]
    fn empty_input() {
        let m = ClusteredMesh::from_triangles(&[], &[], 0.1, 4).unwrap();
        assert_eq!(m.triangle_count(), 0);
        assert!(m.clusters().is_empty());
        assert!(m.cluster_bbox(0).is_empty());
        assert!(m.raycast([0.0; 3], [1.0; 3], 1.0).is_none());
    }

    #[test]
    fn rejects_bad_params() {
        assert!(ClusteredMesh::from_triangles(&[], &[], 0.0, 4).is_err());
        assert!(ClusteredMesh::from_triangles(&[], &[], f32::NAN, 4).is_err());
        assert!(ClusteredMesh::from_triangles(&[], &[], 0.1, 0).is_err());
        assert_eq!(
            ClusteredMesh::from_triangles(&[[f32::NAN; 3]], &[], 0.1, 4).unwrap_err(),
            Error::NonFinite
        );
        assert!(matches!(
            ClusteredMesh::from_triangles(&[[0.0; 3]], &[[0, 0, 5]], 0.1, 4),
            Err(Error::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn extent_overflow_detected() {
        let v = vec![[0.0; 3], [1000.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let r = ClusteredMesh::from_triangles(&v, &[[0, 1, 2]], 0.001, 4);
        assert!(matches!(r, Err(Error::Invalid(_))));
    }

    #[test]
    fn many_vertices_split_clusters() {
        let mut v = Vec::new();
        let mut t = Vec::new();
        for i in 0..300u32 {
            let b = v.len() as u32;
            v.push([i as f32 * 0.01, 0.0, 0.0]);
            v.push([i as f32 * 0.01, 0.0, 0.01]);
            v.push([i as f32 * 0.01, 0.01, 0.0]);
            t.push([b, b + 1, b + 2]);
        }
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 1000).unwrap();
        assert!(m.clusters().len() >= 2);
        assert!(m.clusters().iter().all(|c| c.vertex_count <= 256));
        assert_eq!(m.triangle_count(), 300);
    }

    #[test]
    fn accessors_out_of_range() {
        let (v, t) = grid(2);
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 100).unwrap();
        assert!(m.vertex(9, 0).is_none());
        assert!(m.vertex(0, 999).is_none());
        assert!(m.triangle(0, 999).is_none());
        assert!(m.triangle(9, 0).is_none());
        assert_eq!(m.granularity(), 0.01);
    }

    #[test]
    fn aabb_query() {
        let (v, t) = grid(8);
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 16).unwrap();
        let q = Aabb { min: [0.1, -0.1, 0.1], max: [0.3, 0.1, 0.3] };
        let hits = m.query_aabb(&q);
        assert!(!hits.is_empty() && hits.len() < 20);
        let far = Aabb { min: [90.0; 3], max: [91.0; 3] };
        assert!(m.query_aabb(&far).is_empty());
    }

    #[test]
    fn ray_hits_ground() {
        let (v, t) = grid(8);
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 16).unwrap();
        let (h, _, _) = m.raycast([1.1, 2.0, 1.3], [0.0, -4.0, 0.0], 1.0).unwrap();
        assert!((h - 0.5).abs() < 1e-4);
        assert!(m.raycast([50.0, 2.0, 50.0], [0.0, -4.0, 0.0], 1.0).is_none());
    }

    #[test]
    fn bytes_roundtrip() {
        let (v, t) = grid(6);
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 10).unwrap();
        let b = m.to_bytes();
        assert_eq!(ClusteredMesh::from_bytes(&b).unwrap(), m);
        assert!(b.len() > ClusteredMesh::header_size());
    }

    #[test]
    fn bytes_truncated() {
        let (v, t) = grid(3);
        let b = ClusteredMesh::from_triangles(&v, &t, 0.01, 10).unwrap().to_bytes();
        for cut in [0, 3, 10, b.len() - 1] {
            assert!(matches!(
                ClusteredMesh::from_bytes(&b[..cut]),
                Err(Error::Truncated { .. })
            ));
        }
    }

    #[test]
    fn bytes_corrupt_rejected() {
        let (v, t) = grid(3);
        let mut b = ClusteredMesh::from_triangles(&v, &t, 0.01, 10).unwrap().to_bytes();
        // Corrupt the last local triangle index.
        let n = b.len();
        b[n - 1] = 255;
        assert!(matches!(ClusteredMesh::from_bytes(&b), Err(Error::Invalid(_))));
        let mut bad = vec![0u8; 16];
        bad[..4].copy_from_slice(&0.0f32.to_le_bytes());
        assert!(ClusteredMesh::from_bytes(&bad).is_err());
    }

    #[test]
    fn to_mesh_volume_equivalent() {
        let (v, t) = grid(4);
        let m = ClusteredMesh::from_triangles(&v, &t, 0.01, 8).unwrap();
        let mv = m.to_mesh_volume().unwrap();
        assert_eq!(mv.triangle_count(), m.triangle_count());
        let h = mv.raycast([1.0, 2.0, 1.0], [0.0, -4.0, 0.0], 1.0, 0.0).unwrap();
        assert!((h.0 - 0.5).abs() < 1e-4);
    }
}
