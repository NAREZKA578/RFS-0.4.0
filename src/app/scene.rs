//! Scene-side helpers: the camera anchor, buoyancy-facing material tweaks,
//! the HUD feed and the small diagnostics that touch the rig.

use glam::{Vec2, Vec3};
use rfs_client::net_world::ServerWorldView;
use rfs_client::render::camera::controller::CameraKey;
use rfs_client::render::game_loop::{mirror_camera, SceneRig};
use rfs_client::render::scene::components::MaterialComponent;
use rfs_client::render::ui::hud::{ShipHUDInfo, WeaponHUDInfo, HUD};
use rfs_client::render::CameraController;

/// Where the camera parks when the server world takes over the picture:
/// the offset from our hull's drawn position (a little above and behind it,
/// so the hull and the sea around it fill the frame) and the matching pitch.
/// The yaw is 0, the controller's identity look, which stares at +Z — the
/// offset is negative-Z for exactly that.
const ANCHOR_CAMERA_OFFSET: Vec3 = Vec3::new(0.0, 22.0, -85.0);
pub(super) const ANCHOR_CAMERA_PITCH: f32 = -0.25;

/// Drop every held movement key. Without this, tapping W and pausing leaves
/// the movement flag set, and resuming sends the camera flying on its own.
pub(super) fn release_camera_keys(controller: &mut CameraController) {
    for key in [
        CameraKey::Forward,
        CameraKey::Backward,
        CameraKey::Left,
        CameraKey::Right,
        CameraKey::Up,
        CameraKey::Down,
        CameraKey::RotateLeft,
        CameraKey::RotateRight,
        CameraKey::RotateUp,
        CameraKey::RotateDown,
    ] {
        controller.handle_keyboard(key, false);
    }
}

/// A 1x1 white view, for the `RFS_WHITE_REFLECTION` diagnostic: it isolates
/// the water's own shading from the mirror's output.
pub(super) fn white_reflection_view(device: &rhi::Device) -> Option<rhi::TextureView> {
    let texture = device
        .create_texture(
            1,
            1,
            1,
            rhi::Format::RGBA8_UNORM,
            rhi::TextureUsage::SAMPLED | rhi::TextureUsage::TRANSFER_DST,
            1,
        )
        .ok()?;
    device
        .upload_texture(&texture, &[255, 255, 255, 255])
        .ok()?;
    device
        .create_texture_view(
            &texture,
            &rhi::TextureViewDesc {
                texture: texture.clone(),
                format: None,
                view_type: rhi::TextureViewType::D2,
                aspects: rhi::TextureAspectFlags::COLOR,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: 1,
            },
        )
        .ok()
}

pub(super) fn set_water_wake_radius(rig: &mut SceneRig, radius: f32) {
    let Some(water_id) = rig.water_id else {
        return;
    };
    let Some(entity) = rig.scene.get_entity_mut(water_id) else {
        return;
    };
    let Some(component) = entity.get_component_mut::<MaterialComponent>() else {
        return;
    };
    let Some(water) = component.water_material.as_mut() else {
        return;
    };
    water.set_wake_radius(radius);
}

pub(super) fn set_showcase_ship_scale(rig: &mut SceneRig, scale: Vec3) {
    let Some(id) = rig.ship_id else {
        return;
    };
    let Some(entity) = rig.scene.get_entity_mut(id) else {
        return;
    };
    let Some(transform) = entity.transform_mut() else {
        return;
    };
    transform.set_scale(scale);
}

pub(super) fn stand_down_server_world(
    world_view: &mut Option<ServerWorldView>,
    rig: &mut SceneRig,
) {
    if let Some(view) = world_view.as_mut() {
        view.reset();
        view.sync(&mut rig.scene);
    }
    set_showcase_ship_scale(rig, Vec3::splat(rig.ship_base_scale));
    set_water_wake_radius(rig, 0.0);
}

pub(super) fn place_camera_at_anchor(
    controller: &mut CameraController,
    anchor: Vec3,
    yaw: f32,
    pitch: f32,
    aspect: f32,
) -> Vec3 {
    let position = anchor + ANCHOR_CAMERA_OFFSET;
    *controller.camera_mut() = Box::new(mirror_camera(position, yaw, pitch, aspect));
    position
}

/// Publish the server's own numbers into the HUD model.
///
/// The HUD was a data model nothing filled: these are the facts the snapshot
/// already carries for our hull and our post, so the panels show the live
/// state instead of staying empty.
pub(super) fn feed_hud(hud: &mut HUD, view: &ServerWorldView, compass_at_top: bool) {
    // The compass docks to the edge the player chose in the settings.
    let mut compass = rfs_client::render::ui::hud::HUDCompass::default();
    if compass_at_top {
        compass.anchor = rfs_client::render::ui::hud::CompassAnchor::TopCenter;
        // The offset is measured from the top edge now.
        compass.position = Vec2::new(0.0, 100.0);
    }
    hud.set_compass(compass);
    match view.our_ship_hud() {
        Some(ship) => hud.set_ship_info(ShipHUDInfo {
            name: "OUR SHIP".to_string(),
            hp: ship.health,
            max_hp: ship.max_health,
            speed: ship.speed,
            max_speed: ship.max_speed,
            fuel: ship.fuel,
            max_fuel: ship.max_fuel,
            crew_count: 0,
            max_crew: 0,
            fire_level: 0.0,
            water_level: 0.0,
        }),
        None => hud.set_ship_info(ShipHUDInfo::default()),
    }
    match view.our_station_state() {
        Some(station) => hud.set_weapon_info(WeaponHUDInfo {
            name: format!("{:?}", station.station_type).to_uppercase(),
            ammo: station.ammo_count as usize,
            max_ammo: station.max_ammo as usize,
            // One convention for the bar and the flag: `cooldown` is the
            // time REMAINING (the server's own number), so `ready` is
            // exactly "nothing remains". The old `max - cooldown` was the
            // elapsed time: the bar filled up while `ready` said the
            // opposite.
            cooldown: station.cooldown.clamp(0.0, station.max_cooldown),
            max_cooldown: station.max_cooldown,
            ready: station.cooldown <= 0.0,
            reloading: station.reload_progress < 1.0,
        }),
        None => hud.set_weapon_info(WeaponHUDInfo::default()),
    }
}

#[cfg(test)]
mod map_switch_tests {
    #[test]
    fn the_map_switch_shows_exactly_one_square() {
        use glam::Vec3;
        use rfs_client::render::{Entity, Scene, Transform};

        let mut scene = Scene::new("maps");
        let mut water_entity = Entity::new("map_water");
        water_entity.add_component(Transform::new());
        let water = scene.add_entity(water_entity);
        let mut land_entity = Entity::new("map_land");
        land_entity.add_component(Transform::new());
        let land = scene.add_entity(land_entity);

        let scale = |scene: &Scene, id: usize| {
            scene
                .get_entity(id)
                .and_then(|entity| entity.transform())
                .map(|transform| transform.scale())
                .unwrap_or_default()
        };

        rfs_client::render::game_loop::switch_map(&mut scene, Some(water), Some(land), false);
        assert_eq!(scale(&scene, water), Vec3::ONE, "the water square is shown");
        assert_eq!(scale(&scene, land), Vec3::ZERO, "the land square is hidden");

        rfs_client::render::game_loop::switch_map(&mut scene, Some(water), Some(land), true);
        assert_eq!(scale(&scene, water), Vec3::ZERO);
        assert_eq!(scale(&scene, land), Vec3::ONE);

        // A square that failed to build is simply absent, not a panic.
        rfs_client::render::game_loop::switch_map(&mut scene, None, None, true);
    }
}
