//! Content fingerprinting for replication layers. The delta cache is keyed on
//! these hashes, so every field that affects serialization must be folded in.

use std::hash::{Hash, Hasher};

use rfs_core::math::{Transform, Vec3f};

use super::types::{EntitySnapshot, ProjectileSnapshot};

/// Stable content fingerprint of one layer's replicated content.
///
/// The delta cache is only correct while equal keys mean equal content, so
/// every field that affects serialization is folded in, in vector order (the
/// order itself is deterministic: the snapshot is id-sorted and the layer
/// partition preserves it).
pub fn hash_layer_content(entities: &[EntitySnapshot], projectiles: &[ProjectileSnapshot]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    entities.len().hash(&mut hasher);
    for entity in entities {
        hash_entity(&mut hasher, entity);
    }
    projectiles.len().hash(&mut hasher);
    for projectile in projectiles {
        hash_projectile(&mut hasher, projectile);
    }
    hasher.finish()
}

fn hash_vec3(hasher: &mut impl Hasher, v: &Vec3f) {
    v.x.to_bits().hash(hasher);
    v.y.to_bits().hash(hasher);
    v.z.to_bits().hash(hasher);
}

fn hash_transform(hasher: &mut impl Hasher, t: &Transform) {
    hash_vec3(hasher, &t.position);
    t.rotation.x.to_bits().hash(hasher);
    t.rotation.y.to_bits().hash(hasher);
    t.rotation.z.to_bits().hash(hasher);
    t.rotation.w.to_bits().hash(hasher);
    hash_vec3(hasher, &t.scale);
}

fn hash_entity(hasher: &mut impl Hasher, entity: &EntitySnapshot) {
    entity.entity_id.hash(hasher);
    std::mem::discriminant(&entity.entity_type).hash(hasher);
    hash_transform(hasher, &entity.transform);
    // The fixed form is what the peer receives and treats -0.0 as 0.0.
    entity.position_exact.to_fixed_mm().hash(hasher);
    hash_vec3(hasher, &entity.velocity);
    hash_vec3(hasher, &entity.angular_velocity);
    entity.health.to_bits().hash(hasher);
    entity.max_health.to_bits().hash(hasher);
    entity.flags.bits().hash(hasher);
    if let Some(ship) = &entity.ship_data {
        1u8.hash(hasher);
        ship.ship_class_id.hash(hasher);
        ship.compartments.len().hash(hasher);
        for compartment in &ship.compartments {
            compartment.compartment_id.hash(hasher);
            compartment.water_level.to_bits().hash(hasher);
            compartment.max_water_level.to_bits().hash(hasher);
            compartment.is_sealed.hash(hasher);
            compartment.is_breached.hash(hasher);
            compartment.fire_intensity.to_bits().hash(hasher);
            compartment.pump_active.hash(hasher);
            compartment.connected_compartments.len().hash(hasher);
            for id in compartment.connected_compartments.iter() {
                id.hash(hasher);
            }
        }
        ship.stations.len().hash(hasher);
        for id in &ship.stations {
            id.hash(hasher);
        }
        ship.fuel.to_bits().hash(hasher);
        ship.max_fuel.to_bits().hash(hasher);
        ship.speed.to_bits().hash(hasher);
        ship.max_speed.to_bits().hash(hasher);
        ship.heading.to_bits().hash(hasher);
        ship.rudder_angle.to_bits().hash(hasher);
        ship.throttle.to_bits().hash(hasher);
        if let Some(hit) = &ship.last_hit {
            1u8.hash(hasher);
            hit.hit_tick.hash(hasher);
            hash_vec3(hasher, &hit.position);
            hash_vec3(hasher, &hit.normal);
            hit.compartment.hash(hasher);
            hit.damage.to_bits().hash(hasher);
        } else {
            0u8.hash(hasher);
        }
    } else {
        0u8.hash(hasher);
    }
    if let Some(station) = &entity.station_data {
        1u8.hash(hasher);
        std::mem::discriminant(&station.station_type).hash(hasher);
        station.occupant.hash(hasher);
        station.yaw.to_bits().hash(hasher);
        station.pitch.to_bits().hash(hasher);
        station.reload_progress.to_bits().hash(hasher);
        station.ammo_type.hash(hasher);
        station.ammo_count.hash(hasher);
        station.max_ammo.hash(hasher);
        station.health.to_bits().hash(hasher);
        station.max_health.to_bits().hash(hasher);
        station.cooldown.to_bits().hash(hasher);
        station.max_cooldown.to_bits().hash(hasher);
        station.is_operational.hash(hasher);
    } else {
        0u8.hash(hasher);
    }
    if let Some(player) = &entity.player_data {
        1u8.hash(hasher);
        player.player_id.hash(hasher);
        player.name.hash(hasher);
        player.team.hash(hasher);
        player.current_station.hash(hasher);
        player.current_ship.hash(hasher);
        std::mem::discriminant(&player.posture).hash(hasher);
        player.health.to_bits().hash(hasher);
        player.stamina.to_bits().hash(hasher);
    } else {
        0u8.hash(hasher);
    }
}

fn hash_projectile(hasher: &mut impl Hasher, projectile: &ProjectileSnapshot) {
    projectile.entity_id.hash(hasher);
    std::mem::discriminant(&projectile.projectile_type).hash(hasher);
    // Millimetres, not f64 bits: the fixed form is exactly what the peer
    // receives, and it makes -0.0 and 0.0 hash alike.
    projectile.position.to_fixed_mm().hash(hasher);
    hash_vec3(hasher, &projectile.velocity);
    projectile.spawn_tick.hash(hasher);
    projectile.lifetime.to_bits().hash(hasher);
    projectile.owner.hash(hasher);
    projectile.damage.to_bits().hash(hasher);
    projectile.penetration.to_bits().hash(hasher);
}
