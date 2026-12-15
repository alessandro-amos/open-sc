//! Sweep-and-prune broadphase with collision filter groups and masks.

use std::collections::BTreeMap;

use crate::math::{Aabb, aabb_overlap};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug)]
struct Proxy {
    aabb: Aabb,
    group: u32,
    mask: u32,
}

/// Deterministic sweep-and-prune broadphase along the X axis.
#[derive(Clone, Debug, Default)]
pub struct Broadphase {
    proxies: BTreeMap<u32, Proxy>,
    next_id: u32,
}

impl Broadphase {
    /// Create an empty broadphase.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of live proxies.
    pub fn len(&self) -> usize {
        self.proxies.len()
    }

    /// True when there are no proxies.
    pub fn is_empty(&self) -> bool {
        self.proxies.is_empty()
    }

    /// Insert a proxy and return its handle.
    pub fn insert(&mut self, aabb: Aabb, group: u32, mask: u32) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.proxies.insert(id, Proxy { aabb, group, mask });
        id
    }

    /// Remove a proxy.
    pub fn remove(&mut self, id: u32) -> Result<()> {
        self.proxies
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidHandle(id))
    }

    /// Update a proxy's bounds.
    pub fn update(&mut self, id: u32, aabb: Aabb) -> Result<()> {
        let p = self.proxies.get_mut(&id).ok_or(Error::InvalidHandle(id))?;
        p.aabb = aabb;
        Ok(())
    }

    /// Bounds of a proxy.
    pub fn aabb(&self, id: u32) -> Result<Aabb> {
        self.proxies
            .get(&id)
            .map(|p| p.aabb)
            .ok_or(Error::InvalidHandle(id))
    }

    /// All proxies whose bounds overlap `aabb`, in id order.
    pub fn query(&self, aabb: &Aabb) -> Vec<u32> {
        self.proxies
            .iter()
            .filter(|(_, p)| aabb_overlap(&p.aabb, aabb))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Overlapping, filter-compatible pairs `(a, b)` with `a < b`, sorted.
    pub fn pairs(&self) -> Vec<(u32, u32)> {
        let mut items: Vec<(u32, &Proxy)> = self.proxies.iter().map(|(i, p)| (*i, p)).collect();
        items.sort_by(|a, b| a.1.aabb.min.x.total_cmp(&b.1.aabb.min.x).then(a.0.cmp(&b.0)));
        let mut out = Vec::new();
        for i in 0..items.len() {
            let (ia, pa) = items[i];
            for &(ib, pb) in &items[i + 1..] {
                if pb.aabb.min.x > pa.aabb.max.x {
                    break;
                }
                let filter = (pa.group & pb.mask) != 0 && (pb.group & pa.mask) != 0;
                if filter && aabb_overlap(&pa.aabb, &pb.aabb) {
                    out.push((ia.min(ib), ia.max(ib)));
                }
            }
        }
        out.sort_unstable();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;

    fn bx(x: f32) -> Aabb {
        Aabb::from_center_half(Vec3::new(x, 0.0, 0.0), Vec3::splat(1.0))
    }

    #[test]
    fn empty_has_no_pairs() {
        let b = Broadphase::new();
        assert!(b.is_empty());
        assert!(b.pairs().is_empty());
    }

    #[test]
    fn finds_overlaps() {
        let mut b = Broadphase::new();
        let a = b.insert(bx(0.0), 1, u32::MAX);
        let c = b.insert(bx(1.5), 1, u32::MAX);
        let _far = b.insert(bx(10.0), 1, u32::MAX);
        assert_eq!(b.len(), 3);
        assert_eq!(b.pairs(), vec![(a, c)]);
    }

    #[test]
    fn filters_apply() {
        let mut b = Broadphase::new();
        b.insert(bx(0.0), 1, 2);
        b.insert(bx(0.5), 1, 2);
        assert!(b.pairs().is_empty());
        b.insert(bx(0.2), 2, 1);
        assert_eq!(b.pairs().len(), 2);
    }

    #[test]
    fn update_and_remove() {
        let mut b = Broadphase::new();
        let a = b.insert(bx(0.0), 1, 1);
        let c = b.insert(bx(10.0), 1, 1);
        assert!(b.pairs().is_empty());
        b.update(c, bx(0.5)).unwrap();
        assert_eq!(b.pairs(), vec![(a, c)]);
        b.remove(c).unwrap();
        assert!(b.pairs().is_empty());
        assert_eq!(b.remove(c), Err(Error::InvalidHandle(c)));
        assert_eq!(b.update(c, bx(0.0)), Err(Error::InvalidHandle(c)));
        assert!(b.aabb(c).is_err());
        assert!(b.aabb(a).is_ok());
    }

    #[test]
    fn query_region() {
        let mut b = Broadphase::new();
        let a = b.insert(bx(0.0), 1, 1);
        b.insert(bx(10.0), 1, 1);
        assert_eq!(b.query(&bx(0.5)), vec![a]);
    }

    #[test]
    fn pairs_deterministic_order() {
        let mut b = Broadphase::new();
        for i in 0..5 {
            b.insert(bx(i as f32 * 0.5), 1, 1);
        }
        let p = b.pairs();
        let mut s = p.clone();
        s.sort_unstable();
        assert_eq!(p, s);
        assert_eq!(p.len(), 10);
    }
}
