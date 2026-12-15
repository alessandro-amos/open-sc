//! BVH/KD-tree over triangles and the triangle mesh volume.

use crate::query::{ray_aabb, triangle_hit};
use crate::volume::{Aabb, triangle_normal};
use crate::{Error, Result, V3, add, dot, is_finite3, sub};

const LEAF_MAX: usize = 4;
const MAX_DEPTH: usize = 32;

/// Node payload.
#[derive(Clone, Debug, PartialEq)]
pub enum KdNodeKind {
    /// Interior node.
    Branch {
        /// Split axis (0..3).
        axis: u8,
        /// Split position along the axis.
        split: f32,
        /// Left child node index.
        left: u32,
        /// Right child node index.
        right: u32,
    },
    /// Leaf referencing `items[first..first+count]`.
    Leaf {
        /// First item slot.
        first: u32,
        /// Item count.
        count: u32,
    },
}

/// A tree node with its bounds.
#[derive(Clone, Debug, PartialEq)]
pub struct KdNode {
    /// Bounds of all contained items.
    pub bbox: Aabb,
    /// Payload.
    pub kind: KdNodeKind,
}

/// Spatial acceleration tree over item bounding boxes.
#[derive(Clone, Debug, PartialEq)]
pub struct KdTree {
    nodes: Vec<KdNode>,
    items: Vec<u32>,
}

struct Builder<'a> {
    boxes: &'a [Aabb],
    nodes: Vec<KdNode>,
    items: Vec<u32>,
}

impl Builder<'_> {
    fn build(&mut self, lo: usize, hi: usize, depth: usize) -> u32 {
        let boxes = self.boxes;
        let mut bb = Aabb::EMPTY;
        for &i in &self.items[lo..hi] {
            bb.merge(&boxes[i as usize]);
        }
        let idx = self.nodes.len() as u32;
        if hi - lo <= LEAF_MAX || depth >= MAX_DEPTH {
            self.nodes.push(KdNode {
                bbox: bb,
                kind: KdNodeKind::Leaf { first: lo as u32, count: (hi - lo) as u32 },
            });
            return idx;
        }
        let ext = sub(bb.max, bb.min);
        let mut axis = 0;
        for (i, &e) in ext.iter().enumerate() {
            if e > ext[axis] {
                axis = i;
            }
        }
        let centroid = |i: u32| {
            let b = &boxes[i as usize];
            (b.min[axis] + b.max[axis]) * 0.5
        };
        self.items[lo..hi].sort_by(|&a, &b| centroid(a).total_cmp(&centroid(b)).then(a.cmp(&b)));
        let mid = (lo + hi) / 2;
        let split = centroid(self.items[mid]);
        self.nodes.push(KdNode {
            bbox: bb,
            kind: KdNodeKind::Leaf { first: 0, count: 0 },
        });
        let left = self.build(lo, mid, depth + 1);
        let right = self.build(mid, hi, depth + 1);
        self.nodes[idx as usize].kind = KdNodeKind::Branch {
            axis: axis as u8,
            split,
            left,
            right,
        };
        idx
    }
}

impl KdTree {
    /// Builds a tree over item boxes. Deterministic.
    pub fn build(boxes: &[Aabb]) -> Self {
        let mut b = Builder {
            boxes,
            nodes: Vec::new(),
            items: (0..boxes.len() as u32).collect(),
        };
        if !boxes.is_empty() {
            b.build(0, boxes.len(), 0);
        }
        KdTree { nodes: b.nodes, items: b.items }
    }
    /// Number of nodes.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    /// Nodes (root first).
    pub fn nodes(&self) -> &[KdNode] {
        &self.nodes
    }
    /// Number of indexed items.
    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    fn traverse(&self, mut visit: impl FnMut(&Aabb) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        if self.nodes.is_empty() {
            return out;
        }
        let mut stack = vec![0u32];
        while let Some(n) = stack.pop() {
            let node = &self.nodes[n as usize];
            if !visit(&node.bbox) {
                continue;
            }
            match node.kind {
                KdNodeKind::Branch { left, right, .. } => {
                    stack.push(right);
                    stack.push(left);
                }
                KdNodeKind::Leaf { first, count } => {
                    let (f, c) = (first as usize, count as usize);
                    out.extend_from_slice(&self.items[f..f + c]);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// Candidate items whose leaf bounds overlap `q` (sorted).
    pub fn query_aabb(&self, q: &Aabb) -> Vec<u32> {
        self.traverse(|b| b.overlaps(q))
    }

    /// Candidate items along `o + t*d`, `t` in `[0, tmax]`, with bounds inflated (sorted).
    pub fn query_ray(&self, o: V3, d: V3, tmax: f32, inflate: f32) -> Vec<u32> {
        self.traverse(|b| ray_aabb(o, d, &b.inflated(inflate), tmax).is_some())
    }
}

/// Triangle mesh collision volume with an acceleration tree.
#[derive(Clone, Debug, PartialEq)]
pub struct TriangleMeshVolume {
    vertices: Vec<V3>,
    triangles: Vec<[u32; 3]>,
    bbox: Aabb,
    tree: KdTree,
}

impl TriangleMeshVolume {
    /// Validates input and builds the tree.
    pub fn new(vertices: Vec<V3>, triangles: Vec<[u32; 3]>) -> Result<Self> {
        if vertices.iter().any(|&v| !is_finite3(v)) {
            return Err(Error::NonFinite);
        }
        for t in &triangles {
            for &i in t {
                if i as usize >= vertices.len() {
                    return Err(Error::IndexOutOfRange { index: i as usize, len: vertices.len() });
                }
            }
        }
        let boxes: Vec<Aabb> = triangles
            .iter()
            .map(|t| Aabb::from_points(&t.map(|i| vertices[i as usize])))
            .collect();
        let mut bbox = Aabb::EMPTY;
        for b in &boxes {
            bbox.merge(b);
        }
        let tree = KdTree::build(&boxes);
        Ok(TriangleMeshVolume { vertices, triangles, bbox, tree })
    }
    /// Triangle count.
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }
    /// Mesh bounds.
    pub fn bbox(&self) -> &Aabb {
        &self.bbox
    }
    /// The acceleration tree.
    pub fn tree(&self) -> &KdTree {
        &self.tree
    }
    /// Vertices of triangle `i`.
    pub fn triangle(&self, i: usize) -> Option<[V3; 3]> {
        let t = self.triangles.get(i)?;
        Some(t.map(|v| self.vertices[v as usize]))
    }
    /// Triangles whose bounds overlap `q` (sorted).
    pub fn triangles_in_aabb(&self, q: &Aabb) -> Vec<u32> {
        self.tree
            .query_aabb(q)
            .into_iter()
            .filter(|&i| {
                self.triangle(i as usize)
                    .is_some_and(|t| Aabb::from_points(&t).overlaps(q))
            })
            .collect()
    }
    /// Closest hit along the ray: `(t, normal facing the ray)`.
    pub fn raycast(&self, o: V3, d: V3, tmax: f32, inflate: f32) -> Option<(f32, V3)> {
        let mut best: Option<(f32, V3)> = None;
        for ti in self.tree.query_ray(o, d, tmax, inflate) {
            let Some(tri) = self.triangle(ti as usize) else {
                continue;
            };
            if let Some((t, n)) = triangle_hit(o, d, &tri, tmax, inflate)
                && best.is_none_or(|(b, _)| t < b)
            {
                best = Some((t, n));
            }
        }
        best
    }
    /// Normal of the triangle whose centroid is nearest `p` (Y if empty).
    pub fn closest_triangle_normal(&self, p: V3) -> V3 {
        let mut best: Option<(f32, V3)> = None;
        for i in 0..self.triangles.len() {
            let Some(t) = self.triangle(i) else { continue };
            let c = [
                (t[0][0] + t[1][0] + t[2][0]) / 3.0,
                (t[0][1] + t[1][1] + t[2][1]) / 3.0,
                (t[0][2] + t[1][2] + t[2][2]) / 3.0,
            ];
            let d = sub(c, p);
            let d2 = dot(d, d);
            if best.is_none_or(|(b, _)| d2 < b) {
                best = Some((d2, triangle_normal(t[0], t[1], t[2])));
            }
        }
        best.map_or([0.0, 1.0, 0.0], |(_, n)| n)
    }
    /// Translates all vertices and rebuilds.
    pub fn translated(&self, delta: V3) -> Result<Self> {
        let v = self.vertices.iter().map(|&p| add(p, delta)).collect();
        Self::new(v, self.triangles.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::ray_triangle;

    fn grid(n: usize) -> TriangleMeshVolume {
        let mut v = Vec::new();
        for z in 0..=n {
            for x in 0..=n {
                v.push([x as f32, 0.0, z as f32]);
            }
        }
        let mut t = Vec::new();
        let w = (n + 1) as u32;
        for z in 0..n as u32 {
            for x in 0..n as u32 {
                let a = z * w + x;
                t.push([a, a + 1, a + w]);
                t.push([a + 1, a + w + 1, a + w]);
            }
        }
        TriangleMeshVolume::new(v, t).unwrap()
    }

    #[test]
    fn empty_tree() {
        let t = KdTree::build(&[]);
        assert_eq!(t.node_count(), 0);
        assert!(t.query_aabb(&Aabb::from_points(&[[0.0; 3], [1.0; 3]])).is_empty());
        assert!(t.query_ray([0.0; 3], [1.0, 0.0, 0.0], 1.0, 0.0).is_empty());
    }

    #[test]
    fn small_tree_single_leaf() {
        let boxes = vec![Aabb::from_points(&[[0.0; 3], [1.0; 3]]); 3];
        let t = KdTree::build(&boxes);
        assert_eq!(t.node_count(), 1);
        assert_eq!(t.item_count(), 3);
    }

    #[test]
    fn large_tree_splits() {
        let m = grid(10);
        assert_eq!(m.triangle_count(), 200);
        assert!(m.tree().node_count() > 1);
        assert!(m.tree().nodes().iter().any(|n| matches!(n.kind, KdNodeKind::Branch { .. })));
    }

    #[test]
    fn build_is_deterministic() {
        assert_eq!(grid(6).tree(), grid(6).tree());
    }

    #[test]
    fn all_items_in_leaves_exactly_once() {
        let m = grid(8);
        let all = m.tree().query_aabb(&m.bbox().inflated(1.0));
        assert_eq!(all.len(), m.triangle_count());
        for (i, &v) in all.iter().enumerate() {
            assert_eq!(v as usize, i);
        }
    }

    #[test]
    fn aabb_query_filters() {
        let m = grid(10);
        let q = Aabb::from_points(&[[0.1, -0.1, 0.1], [0.4, 0.1, 0.4]]);
        let hits = m.triangles_in_aabb(&q);
        assert!(!hits.is_empty());
        assert!(hits.len() < 10);
        let far = Aabb::from_points(&[[100.0; 3], [101.0; 3]]);
        assert!(m.triangles_in_aabb(&far).is_empty());
    }

    #[test]
    fn raycast_matches_brute_force() {
        let m = grid(10);
        for k in 0..20 {
            let o = [0.3 + k as f32 * 0.47, 3.0, 9.7 - k as f32 * 0.43];
            let d = [0.05, -6.0, 0.1];
            let mut brute: Option<f32> = None;
            for i in 0..m.triangle_count() {
                let tri = m.triangle(i).unwrap();
                if let Some(t) = ray_triangle(o, d, &tri, 1.0) {
                    brute = Some(brute.map_or(t, |b: f32| b.min(t)));
                }
            }
            let fast = m.raycast(o, d, 1.0, 0.0).map(|h| h.0);
            match (brute, fast) {
                (Some(a), Some(b)) => assert!((a - b).abs() < 1e-5),
                (None, None) => {}
                other => panic!("mismatch {other:?}"),
            }
        }
    }

    #[test]
    fn raycast_straight_down() {
        let m = grid(10);
        let (t, n) = m.raycast([4.2, 5.0, 4.3], [0.0, -10.0, 0.0], 1.0, 0.0).unwrap();
        assert!((t - 0.5).abs() < 1e-5);
        assert_eq!(n, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn raycast_miss() {
        let m = grid(4);
        assert!(m.raycast([50.0, 5.0, 50.0], [0.0, -10.0, 0.0], 1.0, 0.0).is_none());
    }

    #[test]
    fn inflated_raycast_hits_early() {
        let m = grid(4);
        let (t, _) = m.raycast([1.2, 5.0, 1.3], [0.0, -10.0, 0.0], 1.0, 1.0).unwrap();
        assert!((t - 0.4).abs() < 1e-5);
    }

    #[test]
    fn invalid_index_rejected() {
        let r = TriangleMeshVolume::new(vec![[0.0; 3]], vec![[0, 0, 1]]);
        assert_eq!(r.unwrap_err(), Error::IndexOutOfRange { index: 1, len: 1 });
    }

    #[test]
    fn non_finite_rejected() {
        let r = TriangleMeshVolume::new(vec![[f32::NAN, 0.0, 0.0]], vec![]);
        assert_eq!(r.unwrap_err(), Error::NonFinite);
    }

    #[test]
    fn empty_mesh_ok() {
        let m = TriangleMeshVolume::new(vec![], vec![]).unwrap();
        assert!(m.bbox().is_empty());
        assert_eq!(m.closest_triangle_normal([0.0; 3]), [0.0, 1.0, 0.0]);
        assert!(m.triangle(0).is_none());
    }

    #[test]
    fn translate_moves_bbox() {
        let m = grid(2).translated([10.0, 0.0, 0.0]).unwrap();
        assert_eq!(m.bbox().min[0], 10.0);
    }
}
