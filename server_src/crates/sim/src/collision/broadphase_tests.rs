use super::broadphase::Broadphase;
use super::*;
use rfs_core::entity::EntityId;
use rfs_core::math::{Bounds, Transform, Vec3f};

/// Bug №243: `update_object` only removed the id from cells the object had
/// *left*, then pushed it into the current cells unconditionally. A
/// stationary object therefore accumulated one more copy of its id per
/// call, without bound.
#[test]
fn a_stationary_object_does_not_accumulate_duplicate_ids() {
    let mut bp = Broadphase::new();
    let id = EntityId::new(1);
    let t = Transform {
        position: Vec3f::new(10.0, 10.0, 10.0),
        ..Default::default()
    };
    let bounds = Bounds::new(
        t.position - Vec3f::new(50.0, 50.0, 50.0),
        t.position + Vec3f::new(50.0, 50.0, 50.0),
    );

    bp.add_object(id, bounds);
    // Many update calls at the same position — the worst case.
    for _ in 0..100 {
        bp.update_object(id, bounds);
    }

    let mut total = 0usize;
    let mut duplicates = 0usize;
    for cell in bp.grid.values() {
        for (i, a) in cell.iter().enumerate() {
            total += 1;
            if cell[i + 1..].contains(a) {
                duplicates += 1;
            }
        }
    }
    assert_eq!(
        duplicates, 0,
        "the same id was stored more than once in a cell"
    );
    // And membership is bounded by the number of cells the bounds cover.
    let expected_cells = 8usize;
    assert!(
        total <= expected_cells + 64,
        "membership grew with the call count: {total} entries"
    );
}

#[test]
fn moving_an_object_relocates_it_without_duplicates() {
    let mut bp = Broadphase::new();
    let id = EntityId::new(2);
    // `add_object` registers the bounds and the grid membership; updates
    // move that membership without leaving duplicates behind (bug №243).
    let start = Transform {
        position: Vec3f::ZERO,
        ..Default::default()
    };
    let bounds_at = |t: &Transform| {
        Bounds::new(
            t.position - Vec3f::new(50.0, 50.0, 50.0),
            t.position + Vec3f::new(50.0, 50.0, 50.0),
        )
    };
    bp.add_object(id, bounds_at(&start));

    for i in 0..50 {
        let t = Transform {
            position: Vec3f::new(i as f32 * 500.0, 0.0, 0.0),
            ..Default::default()
        };
        bp.update_object(id, bounds_at(&t));
    }

    for cell in bp.grid.values() {
        let mut seen = std::collections::HashSet::new();
        for a in cell {
            assert!(seen.insert(*a), "duplicate id {a:?} in one cell");
        }
    }
}

/// Regression: the cell coordinate was clamped to ±`MAX_CELLS_PER_AXIS`,
/// a limit meant for an object's SIZE. Everything past 6.4 km at a 100 m
/// cell shared one bucket, so far-apart objects were paired with everything
/// else out there (O(n²)). Cells are i64 space narrowed to i32; only the
/// per-axis span of one object is clamped.
#[test]
fn distant_objects_keep_distinct_cells() {
    let bp = Broadphase::new();
    let at_10km = bp.world_to_cell(Vec3f::new(10_000.0, 0.0, 0.0));
    let at_20km = bp.world_to_cell(Vec3f::new(20_000.0, 0.0, 0.0));
    assert_ne!(
        at_10km, at_20km,
        "objects 10 km apart collapsed into the same cell"
    );
    assert_eq!(at_10km.0, 100, "10 km at a 100 m cell is cell 100");
    assert_eq!(at_20km.0, 200, "20 km at a 100 m cell is cell 200");
}

/// Bug №1035: pairing recovered each candidate's slot with a linear scan
/// of the whole object list, per cell entry. The slot now comes from one
/// id→slot map built per query; this pins the produced pair set against an
/// independently computed reference on a crowded scene.
#[test]
fn pairing_matches_an_independent_cell_reference_on_a_crowded_scene() {
    let mut bp = Broadphase::new();
    let mut objects = Vec::new();
    for n in 0..60u64 {
        let position = Vec3f::new(
            (n % 5) as f32 * 45.0,
            ((n / 5) % 4) as f32 * 30.0,
            (n / 20) as f32 * 70.0,
        );
        let half = Vec3f::new(20.0, 20.0, 20.0);
        let bounds = Bounds::new(position - half, position + half);
        let object = CollisionObject {
            entity_id: EntityId::new(n),
            shapes: Vec::new(),
            transform: Transform::from_position(position),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            mass: 1.0,
            is_static: true,
            collision_layers: u32::MAX,
            collision_mask: u32::MAX,
        };
        bp.add_object(object.entity_id, bounds);
        objects.push(object);
    }

    let pairs: std::collections::HashSet<(usize, usize)> =
        bp.get_pairs(&objects).into_iter().collect();

    // Independent reference: two objects are a candidate pair exactly when
    // their cell ranges intersect.
    let range = |id: EntityId| {
        let bounds = bp.object_bounds[&id];
        (bp.world_to_cell(bounds.min), bp.world_to_cell(bounds.max))
    };
    let intersects = |a: ((i32, i32, i32), (i32, i32, i32)),
                      b: ((i32, i32, i32), (i32, i32, i32))| {
        a.0 .0 <= b.1 .0
            && b.0 .0 <= a.1 .0
            && a.0 .1 <= b.1 .1
            && b.0 .1 <= a.1 .1
            && a.0 .2 <= b.1 .2
            && b.0 .2 <= a.1 .2
    };
    let mut expected = std::collections::HashSet::new();
    for i in 0..objects.len() {
        for j in (i + 1)..objects.len() {
            if intersects(range(objects[i].entity_id), range(objects[j].entity_id)) {
                expected.insert((i, j));
            }
        }
    }

    assert!(
        expected.len() > 20,
        "the scene must be crowded enough: {} pairs",
        expected.len()
    );
    assert_eq!(pairs, expected, "the resolved pair set drifted");
}
