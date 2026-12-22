use rfs_core::math::Vec3f;
use rfs_core::packet::ProjectileType;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const GRAVITY: f32 = 9.81;
pub const WATER_DENSITY: f32 = rfs_core::ocean::SEAWATER_DENSITY_KG_PER_M3;
pub const AIR_DENSITY: f32 = 1.225;
pub const DRAG_COEFFICIENT_SPHERE: f32 = 0.47;
pub const DRAG_COEFFICIENT_STREAM: f32 = 0.04;

/// Below this speed a projectile is at rest and is spent (Bug №608).
///
/// The integrators used to hold this as a bare `0.1` in two places and the tick
/// knew nothing about it, so a shell that lost its speed to drag stopped moving
/// and was never retired: it sat at one point for the rest of its 12 s life and
/// was replicated to every client the whole time. One named constant, because
/// "asleep" has to mean the same thing to the integrator and to the loop that
/// decides what still exists.
pub const RESTING_SPEED: f32 = 0.1;

/// Bug №664 (remainder): how much of its speed a shell keeps reflecting off a
/// hull plate. The same number the penetration model uses for the ricochet
/// branch of `post_penetration_velocity` — one meaning, one constant, and the
/// follow-up flight (`simulate_ricochet`) reads it too, so the bounce the
/// shell flies and the reflection the model priced cannot drift apart.
pub const RICOCHET_ELASTICITY: f32 = 0.3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BallisticsConfig {
    pub gravity: f32,
    pub air_density: f32,
    pub water_density: f32,
    pub enable_water_physics: bool,
    pub enable_ricochet: bool,
    pub ricochet_angle_threshold: f32,
    pub max_ricochets: u32,
    pub penetration_rng_factor: f32,
}

impl Default for BallisticsConfig {
    fn default() -> Self {
        Self {
            gravity: GRAVITY,
            air_density: AIR_DENSITY,
            water_density: WATER_DENSITY,
            enable_water_physics: true,
            enable_ricochet: true,
            ricochet_angle_threshold: 0.707,
            max_ricochets: 2,
            penetration_rng_factor: 0.1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectileConfig {
    pub projectile_type: ProjectileType,
    pub mass: f32,
    pub diameter: f32,
    pub drag_coefficient: f32,
    pub initial_velocity: f32,
    pub max_range: f32,
    pub damage: f32,
    pub penetration: f32,
    pub explosion_radius: f32,
    pub fuse_delay: f32,
    pub is_guided: bool,
    pub turn_rate: f32,
}

impl ProjectileConfig {
    pub fn cannonball() -> Self {
        Self {
            projectile_type: ProjectileType::Cannonball,
            mass: 18.0,
            diameter: 0.15,
            drag_coefficient: DRAG_COEFFICIENT_SPHERE,
            initial_velocity: 400.0,
            max_range: 5000.0,
            damage: 100.0,
            penetration: 50.0,
            explosion_radius: 0.0,
            fuse_delay: 0.0,
            is_guided: false,
            turn_rate: 0.0,
        }
    }

    pub fn explosive_shell() -> Self {
        Self {
            projectile_type: ProjectileType::ExplosiveShell,
            mass: 20.0,
            diameter: 0.15,
            drag_coefficient: DRAG_COEFFICIENT_SPHERE,
            initial_velocity: 350.0,
            max_range: 6000.0,
            damage: 150.0,
            penetration: 30.0,
            explosion_radius: 10.0,
            fuse_delay: 0.5,
            is_guided: false,
            turn_rate: 0.0,
        }
    }

    pub fn armor_piercing() -> Self {
        Self {
            projectile_type: ProjectileType::ArmorPiercing,
            mass: 22.0,
            diameter: 0.12,
            drag_coefficient: DRAG_COEFFICIENT_STREAM,
            initial_velocity: 800.0,
            max_range: 8000.0,
            damage: 200.0,
            penetration: 200.0,
            explosion_radius: 0.0,
            fuse_delay: 0.0,
            is_guided: false,
            turn_rate: 0.0,
        }
    }

    pub fn chain_shot() -> Self {
        Self {
            projectile_type: ProjectileType::ChainShot,
            mass: 15.0,
            diameter: 0.2,
            drag_coefficient: 1.2,
            initial_velocity: 200.0,
            max_range: 1000.0,
            damage: 50.0,
            penetration: 10.0,
            explosion_radius: 0.0,
            fuse_delay: 0.0,
            is_guided: false,
            turn_rate: 0.0,
        }
    }

    pub fn torpedo() -> Self {
        Self {
            projectile_type: ProjectileType::Torpedo,
            mass: 800.0,
            diameter: 0.53,
            drag_coefficient: DRAG_COEFFICIENT_STREAM,
            initial_velocity: 50.0,
            max_range: 10000.0,
            damage: 5000.0,
            penetration: 100.0,
            explosion_radius: 20.0,
            fuse_delay: 2.0,
            is_guided: true,
            turn_rate: 10.0,
        }
    }

    // Bug №161: GrapeShot and DepthCharge mapped in station ammo but had no
    // ballistics config — they fell back to the legacy gravity Euler and,
    // worse, their max_range/damage were fabricated here.
    pub fn grape_shot() -> Self {
        Self {
            projectile_type: ProjectileType::GrapeShot,
            mass: 8.0,
            diameter: 0.5,
            drag_coefficient: 1.5,
            initial_velocity: 300.0,
            max_range: 400.0,
            damage: 15.0,
            penetration: 5.0,
            explosion_radius: 0.0,
            fuse_delay: 0.0,
            is_guided: false,
            turn_rate: 0.0,
        }
    }

    pub fn depth_charge() -> Self {
        Self {
            projectile_type: ProjectileType::DepthCharge,
            mass: 120.0,
            diameter: 0.35,
            drag_coefficient: 1.0,
            initial_velocity: 25.0,
            max_range: 150.0,
            damage: 300.0,
            penetration: 0.0,
            explosion_radius: 25.0,
            fuse_delay: 5.0,
            is_guided: false,
            turn_rate: 0.0,
        }
    }

    /// The one place that answers "what does this projectile type do".
    ///
    /// Bug №193: these numbers existed and were correct, but nothing read them.
    /// `Station::get_damage` returned a hardcoded 100 for any gun, so a
    /// torpedo's declared 5000 never reached a `Projectile` — 100 damage per
    /// shot against a 10000 hull is a hundred shots to sink a ship. The
    /// constructor is the source of truth; this resolves a runtime type to it,
    /// so there is exactly one answer per type rather than one per call site.
    pub fn for_type(projectile_type: ProjectileType) -> Self {
        match projectile_type {
            ProjectileType::Cannonball => Self::cannonball(),
            ProjectileType::ExplosiveShell => Self::explosive_shell(),
            ProjectileType::ArmorPiercing => Self::armor_piercing(),
            ProjectileType::ChainShot => Self::chain_shot(),
            ProjectileType::GrapeShot => Self::grape_shot(),
            ProjectileType::Torpedo => Self::torpedo(),
            ProjectileType::DepthCharge => Self::depth_charge(),
        }
    }

    /// Upper bound on flight time, derived from this round's own range and
    /// muzzle speed with a 2x margin.
    ///
    /// Bug №1038: the tick hardcoded 12 s for every round, which cut slow ones
    /// far short of their declared range — a torpedo at 50 m/s lived 600 m of
    /// its 10 km. The lifetime is a safety net; `max_range` and coming to rest
    /// still retire a shell first.
    pub fn flight_lifetime(&self) -> f32 {
        let speed = self.initial_velocity;
        let range = self.max_range;
        if !speed.is_finite() || speed <= 0.0 || !range.is_finite() || range <= 0.0 {
            return 12.0;
        }
        (range / speed * 2.0).clamp(1.0, 600.0)
    }
}

pub struct BallisticsCalculator {
    config: BallisticsConfig,
    projectile_configs: HashMap<ProjectileType, ProjectileConfig>,
}

impl BallisticsCalculator {
    pub fn new(config: BallisticsConfig) -> Self {
        let mut configs = HashMap::new();
        configs.insert(ProjectileType::Cannonball, ProjectileConfig::cannonball());
        configs.insert(
            ProjectileType::ExplosiveShell,
            ProjectileConfig::explosive_shell(),
        );
        configs.insert(
            ProjectileType::ArmorPiercing,
            ProjectileConfig::armor_piercing(),
        );
        configs.insert(ProjectileType::ChainShot, ProjectileConfig::chain_shot());
        configs.insert(ProjectileType::Torpedo, ProjectileConfig::torpedo());
        // Bug №161: register the missing ammo types so they fly by their real
        // ballistics instead of the legacy gravity fallback.
        configs.insert(ProjectileType::GrapeShot, ProjectileConfig::grape_shot());
        configs.insert(
            ProjectileType::DepthCharge,
            ProjectileConfig::depth_charge(),
        );

        Self {
            config,
            projectile_configs: configs,
        }
    }

    pub fn get_config(&self, projectile_type: ProjectileType) -> Option<&ProjectileConfig> {
        self.projectile_configs.get(&projectile_type)
    }

    /// Read-only view of the ballistics config: `max_ricochets` gates the
    /// bounce count on the live path (Bug №664 remainder), and the fire-control
    /// solution shares the very calculator the tick loop flies shells with, so
    /// the two cannot read different rules.
    pub fn config(&self) -> &BallisticsConfig {
        &self.config
    }

    pub fn calculate_trajectory(
        &self,
        position: Vec3f,
        direction: Vec3f,
        projectile_type: ProjectileType,
        max_time: f32,
        time_step: f32,
    ) -> Vec<TrajectoryPoint> {
        let Some(config) = self.projectile_configs.get(&projectile_type) else {
            return Vec::new();
        };
        let mut points = Vec::new();

        let mut pos = position;
        let mut vel = direction.normalize() * config.initial_velocity;
        let mut time = 0.0;

        while time < max_time && pos.y > -10.0 {
            points.push(TrajectoryPoint {
                time,
                position: pos,
                velocity: vel,
                speed: vel.length(),
            });

            let (new_pos, new_vel) = self.integrate_step(pos, vel, config, time_step);
            pos = new_pos;
            vel = new_vel;
            // Bug №242: `time += time_step` with `time_step <= 0` never advances
            // `time`, so the loop condition never became false and the calling
            // thread hung forever. Any non-positive or non-finite step is a
            // caller error, and it is now rejected instead of hanging.
            let next_time = time + time_step;
            if !next_time.is_finite() || next_time <= time {
                eprintln!(
                    "[sim] calculate_trajectory: time_step {time_step} does not advance time; \
                     stopping integration to avoid an infinite loop"
                );
                break;
            }
            time = next_time;
        }

        points
    }

    /// Air integration for one step: gravity + quadratic drag (plan §4).
    /// Exported so the tick loop flies shells through this instead of a
    /// hardcoded Euler step.
    pub fn integrate_step(
        &self,
        position: Vec3f,
        velocity: Vec3f,
        config: &ProjectileConfig,
        dt: f32,
    ) -> (Vec3f, Vec3f) {
        let speed = velocity.length();
        if speed < RESTING_SPEED {
            return (position, velocity);
        }

        let drag_force = self.calculate_drag(speed, config);
        let drag_accel = drag_force / config.mass;
        let drag_dir = -velocity.normalize();

        let gravity = Vec3f::new(0.0, -self.config.gravity, 0.0);
        let total_accel = gravity + drag_dir * drag_accel;

        // Semi-implicit Euler: the position rides the already-clamped
        // velocity, so a huge drag step can stop the shell but never
        // teleport it.
        let new_vel = self.clamp_no_reverse(velocity, velocity + total_accel * dt);
        let new_pos = position + new_vel * dt;

        (new_pos, new_vel)
    }

    /// Quadratic drag in one medium. The medium is the caller's, never the
    /// projectile's: a torpedo fired into the air is still in air, and the
    /// water density belongs to `simulate_underwater` alone.
    fn drag_in_medium(&self, speed: f32, config: &ProjectileConfig, density: f32) -> f32 {
        let area = (config.diameter * 0.5).powi(2) * std::f32::consts::PI;
        0.5 * density * speed * speed * config.drag_coefficient * area
    }

    fn calculate_drag(&self, speed: f32, config: &ProjectileConfig) -> f32 {
        self.drag_in_medium(speed, config, self.config.air_density)
    }

    pub fn calculate_penetration(
        &self,
        projectile: &ProjectileConfig,
        impact_velocity: Vec3f,
        impact_normal: Vec3f,
        armor_thickness: f32,
        armor_angle: f32,
    ) -> PenetrationResult {
        let impact_speed = impact_velocity.length();
        // normalize() is zero-safe (returns ZERO), but fp rounding can push
        // the dot a hair past 1.0 — clamp before acos or impact_angle is NaN.
        let cos_angle = impact_velocity
            .normalize()
            .dot(impact_normal)
            .abs()
            .clamp(0.0, 1.0);
        let impact_angle = cos_angle.acos();
        let effective_thickness = armor_thickness / armor_angle.cos().max(0.01);

        let mut penetration =
            projectile.penetration * (impact_speed / projectile.initial_velocity).sqrt();

        // Bug №156: the "RNG factor" was a nonexistent RNG — the expression
        // `(2*penetration_rng_factor-1)*0.5` with the default 0.1 evaluated to
        // a constant -0.4, i.e. every shot ate a flat 40% of its penetration.
        // Derive a deterministic jitter from the impact itself (keeps replays
        // deterministic, unlike fastrand) and center it on +1.0 so the roll is
        // -factor..+factor around the base value.
        if self.config.penetration_rng_factor > 0.0
            && self.config.penetration_rng_factor.is_finite()
        {
            let seed = impact_velocity.x * 0.7243
                + impact_velocity.y * 0.5129
                + impact_velocity.z * 0.1967
                + impact_normal.x * 0.3181
                + impact_normal.z * 0.5637;
            let jitter = (seed.rem_euclid(1.0) * 2.0 - 1.0).clamp(-1.0, 1.0);
            penetration *= 1.0 + jitter * self.config.penetration_rng_factor;
            penetration = penetration.max(0.0);
        }

        let ricochet = self.config.enable_ricochet
            && impact_angle > self.config.ricochet_angle_threshold
            && projectile.projectile_type != ProjectileType::ExplosiveShell;

        let penetrated = penetration > effective_thickness && !ricochet;
        let remaining_penetration = (penetration - effective_thickness).max(0.0);

        let post_pen_velocity = if penetrated {
            let speed_loss = effective_thickness / penetration.max(0.01);
            impact_velocity * (1.0 - speed_loss * 0.5)
        } else if ricochet {
            // Bug №664 (remainder): the reflection is spelled out once, in
            // `simulate_ricochet` — the same helper the live bounce uses, so
            // the model's priced velocity and the shell's actual follow-up
            // flight are the same formula and the same elasticity.
            self.simulate_ricochet(impact_velocity, impact_normal, RICOCHET_ELASTICITY)
        } else {
            Vec3f::ZERO
        };

        PenetrationResult {
            penetrated,
            ricochet,
            penetration_depth: penetration.min(effective_thickness),
            remaining_penetration,
            post_penetration_velocity: post_pen_velocity,
            effective_armor_thickness: effective_thickness,
            impact_angle,
        }
    }

    pub fn calculate_damage(
        &self,
        projectile: &ProjectileConfig,
        penetration_result: &PenetrationResult,
        distance: f32,
    ) -> f32 {
        let mut damage = projectile.damage;

        let range_factor = 1.0 - (distance / projectile.max_range).min(1.0) * 0.3;
        damage *= range_factor;

        if penetration_result.ricochet {
            damage *= 0.25;
        } else if penetration_result.penetrated {
            damage *= 1.0 + penetration_result.remaining_penetration * 0.01;
        } else {
            damage *= 0.5;
        }

        damage.max(1.0)
    }

    pub fn simulate_ricochet(&self, velocity: Vec3f, normal: Vec3f, elasticity: f32) -> Vec3f {
        let dot = velocity.dot(normal);
        if dot >= 0.0 {
            return velocity;
        }

        let reflected = velocity - normal * 2.0 * dot;
        reflected * elasticity
    }

    /// Where a downward-moving projectile crosses `water_level` inside the
    /// NEXT `dt` seconds.
    ///
    /// Stage II: `time_to_entry` is SECONDS, on the same scale as the `dt` the
    /// caller integrates with. It used to be compared against the bare number
    /// `1.0` while the tick multiplied it by `dt` again, so a shell one tick
    /// from the surface was treated as if it had crossed in 1/30 of a tick and
    /// spent almost the whole step underwater. Passing `dt` in makes the unit
    /// part of the signature: a crossing outside this step is not an entry.
    pub fn check_water_entry(
        &self,
        position: Vec3f,
        velocity: Vec3f,
        water_level: f32,
        dt: f32,
    ) -> Option<WaterEntryResult> {
        if !self.config.enable_water_physics
            || !dt.is_finite()
            || dt <= 0.0
            || !position.is_finite()
            || !velocity.is_finite()
        {
            return None;
        }

        if position.y >= water_level && velocity.y < 0.0 {
            let time_to_water = (position.y - water_level) / -velocity.y;
            if time_to_water >= 0.0 && time_to_water < dt {
                // The straight-line crossing point is only a clock: the caller
                // integrates the AIR part of the step first with the real
                // integrator, then switches to water at that time. Gravity and
                // drag therefore stay continuous across the boundary.
                let entry_pos = position + velocity * time_to_water;

                return Some(WaterEntryResult {
                    entry_position: entry_pos,
                    entry_velocity: velocity,
                    time_to_entry: time_to_water,
                });
            }
        }

        None
    }

    pub fn simulate_underwater(
        &self,
        position: Vec3f,
        velocity: Vec3f,
        config: &ProjectileConfig,
        dt: f32,
    ) -> (Vec3f, Vec3f) {
        let speed = velocity.length();
        if speed < RESTING_SPEED {
            return (position, Vec3f::ZERO);
        }

        let drag_force = self.calculate_drag_underwater(speed, config);
        let drag_accel = drag_force / config.mass;
        let drag_dir = -velocity.normalize();

        let buoyancy = Vec3f::new(0.0, self.config.water_density * 9.81 * 0.001, 0.0);
        let total_accel = drag_dir * drag_accel + buoyancy / config.mass;

        let new_vel = self.clamp_no_reverse(velocity, velocity + total_accel * dt);
        let new_pos = position + new_vel * dt;

        (new_pos, new_vel)
    }

    /// Explicit Euler goes unstable when one step removes more speed than
    /// the shell holds (water entry at 400 m/s with the x10 water drag):
    /// drag may stop the shell dead, never slingshot it backwards.
    fn clamp_no_reverse(&self, old_velocity: Vec3f, new_velocity: Vec3f) -> Vec3f {
        if new_velocity.dot(old_velocity) < 0.0 {
            Vec3f::ZERO
        } else {
            new_velocity
        }
    }

    fn calculate_drag_underwater(&self, speed: f32, config: &ProjectileConfig) -> f32 {
        self.drag_in_medium(speed, config, self.config.water_density) * 10.0
    }

    /// Both ideal (drag-free) arcs that hit `to` from `from`.
    ///
    /// Stage II: the old solver kept only one root and, worse, chose it with
    /// `angle1 < angle2` — but the "+" root is ALWAYS the larger one, so the
    /// high arc was unreachable by construction. It also refused a negative
    /// angle, which made every downhill target unsolvable. Returning both
    /// roots (low first) lets fire control price them against the real drag
    /// integrator instead of guessing.
    pub fn solve_ballistic_arcs(
        &self,
        from: Vec3f,
        to: Vec3f,
        projectile_type: ProjectileType,
    ) -> Vec<BallisticSolution> {
        let Some(config) = self.projectile_configs.get(&projectile_type) else {
            return Vec::new();
        };
        let v0 = config.initial_velocity;
        let g = self.config.gravity;

        // Degenerate inputs: no muzzle velocity, no gravity, or a purely
        // vertical shot — the closed form divides by these.
        if v0 <= 0.0 || g <= 0.0 || !v0.is_finite() || !g.is_finite() {
            return Vec::new();
        }
        if !from.is_finite() || !to.is_finite() {
            return Vec::new();
        }

        let dx = to.x - from.x;
        let dz = to.z - from.z;
        let horizontal_dist = (dx * dx + dz * dz).sqrt();
        if horizontal_dist < 1e-3 || !horizontal_dist.is_finite() {
            return Vec::new();
        }
        let dy = to.y - from.y;

        let v0_sq = v0 * v0;
        let v0_quad = v0_sq * v0_sq;
        let discriminant = v0_quad - g * (g * horizontal_dist * horizontal_dist + 2.0 * dy * v0_sq);
        // A hair of round-off at the maximum-range tangent still has a real
        // solution; anything further below zero is genuinely unreachable.
        if discriminant < -1e-3 || !discriminant.is_finite() {
            return Vec::new();
        }
        let sqrt_disc = discriminant.max(0.0).sqrt();

        // The fleet's yaw convention (station::calculate_fire_direction,
        // BallisticSolution::direction): forward = (sin yaw, 0, cos yaw), so the
        // bearing of a displacement is atan2(x, z), not atan2(z, x). The old
        // pair swapped the horizontal axes: the solution priced its arc along a
        // direction 90° off the target's real bearing.
        let yaw = dx.atan2(dz);
        let roots = [
            (v0_sq - sqrt_disc) / (g * horizontal_dist),
            (v0_sq + sqrt_disc) / (g * horizontal_dist),
        ];
        let mut solutions = Vec::with_capacity(2);
        for (index, tangent) in roots.into_iter().enumerate() {
            if !tangent.is_finite() {
                continue;
            }
            let pitch = tangent.atan();
            // A barrel at 90° has no horizontal component to divide by, and a
            // pitch past 1.55 rad is not an aim a turret can reach anyway.
            if pitch.abs() >= 1.55 {
                continue;
            }
            let time_of_flight = horizontal_dist / (v0 * pitch.cos());
            if !time_of_flight.is_finite() || time_of_flight < 0.0 {
                continue;
            }
            let vertical = v0 * pitch.sin();
            // A descending shot never rises above its muzzle: the old formula
            // squared the vertical speed and always reported a positive apex.
            let max_height = if vertical > 0.0 {
                from.y + vertical * vertical / (2.0 * g)
            } else {
                from.y
            };
            solutions.push(BallisticSolution {
                arc: if index == 0 {
                    BallisticArc::Low
                } else {
                    BallisticArc::High
                },
                pitch,
                yaw,
                time_of_flight,
                max_height,
                initial_velocity: v0,
            });
        }
        solutions
    }

    /// The low-arc solution, kept as the simple answer for callers that do not
    /// price drag. Fire control uses [`Self::solve_ballistic_arcs`] so the high
    /// arc is not silently discarded.
    pub fn solve_ballistic_arc(
        &self,
        from: Vec3f,
        to: Vec3f,
        projectile_type: ProjectileType,
    ) -> Option<BallisticSolution> {
        self.solve_ballistic_arcs(from, to, projectile_type)
            .into_iter()
            .next()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrajectoryPoint {
    pub time: f32,
    pub position: Vec3f,
    pub velocity: Vec3f,
    pub speed: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PenetrationResult {
    pub penetrated: bool,
    pub ricochet: bool,
    pub penetration_depth: f32,
    pub remaining_penetration: f32,
    pub post_penetration_velocity: Vec3f,
    pub effective_armor_thickness: f32,
    pub impact_angle: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaterEntryResult {
    pub entry_position: Vec3f,
    pub entry_velocity: Vec3f,
    /// Seconds from the start of the caller's step to the surface crossing.
    pub time_to_entry: f32,
}

/// Which ideal parabola a solution describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BallisticArc {
    Low,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BallisticSolution {
    pub arc: BallisticArc,
    pub pitch: f32,
    pub yaw: f32,
    pub time_of_flight: f32,
    pub max_height: f32,
    pub initial_velocity: f32,
}

impl BallisticSolution {
    pub fn direction(&self) -> Vec3f {
        let cp = self.pitch.cos();
        Vec3f::new(cp * self.yaw.sin(), self.pitch.sin(), cp * self.yaw.cos())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug №1038: the flight lifetime must cover the round's declared range.
    /// The fixed 12 s gave a torpedo only 600 m of its 10 km.
    #[test]
    fn a_rounds_lifetime_covers_its_declared_range() {
        for kind in [
            ProjectileType::Cannonball,
            ProjectileType::ExplosiveShell,
            ProjectileType::ArmorPiercing,
            ProjectileType::ChainShot,
            ProjectileType::GrapeShot,
            ProjectileType::Torpedo,
            ProjectileType::DepthCharge,
        ] {
            let config = ProjectileConfig::for_type(kind);
            let ideal = config.max_range / config.initial_velocity;
            assert!(
                config.flight_lifetime() >= ideal,
                "{kind:?}: lifetime {} shorter than the ideal flight {ideal}",
                config.flight_lifetime()
            );
            assert!(config.flight_lifetime() <= 600.0);
        }
        let torpedo = ProjectileConfig::for_type(ProjectileType::Torpedo);
        assert!(
            torpedo.flight_lifetime() > 12.0,
            "the old fixed 12 s cut the torpedo short"
        );

        let broken = ProjectileConfig {
            initial_velocity: 0.0,
            ..ProjectileConfig::cannonball()
        };
        assert_eq!(
            broken.flight_lifetime(),
            12.0,
            "a degenerate config keeps the old guard"
        );
    }

    /// Bug №193: these configs were correct and completely unread. A torpedo's
    /// declared 5000 damage never reached a projectile, because the station
    /// returned a hardcoded 100 instead. `for_type` is now the answer.
    #[test]
    fn a_torpedo_carries_its_declared_damage() {
        let torpedo = ProjectileConfig::for_type(ProjectileType::Torpedo);
        assert_eq!(torpedo.damage, 5000.0, "the torpedo lost its damage");
        assert_eq!(torpedo.max_range, 10000.0);
        assert_eq!(torpedo.explosion_radius, 20.0);
    }

    /// The head-to-head that makes the regression visible: a torpedo must be
    /// worth fifty times a cannonball, which is exactly what the hardcoded 100
    /// denied. Against a 10000 hull the old path needed a hundred shots.
    #[test]
    fn a_torpedo_is_worth_far_more_than_a_cannonball() {
        let cannon = ProjectileConfig::for_type(ProjectileType::Cannonball);
        let torpedo = ProjectileConfig::for_type(ProjectileType::Torpedo);
        assert_eq!(cannon.damage, 100.0);
        assert_eq!(
            torpedo.damage / cannon.damage,
            50.0,
            "a torpedo is no longer worth fifty cannonballs"
        );
    }

    /// Every variant must resolve, and each to its own constructor. A missing
    /// arm would silently fall back to a default and reintroduce the original
    /// bug in a new place.
    #[test]
    fn every_projectile_type_resolves_to_its_own_config() {
        let all = [
            ProjectileType::Cannonball,
            ProjectileType::ExplosiveShell,
            ProjectileType::ArmorPiercing,
            ProjectileType::ChainShot,
            ProjectileType::GrapeShot,
            ProjectileType::Torpedo,
            ProjectileType::DepthCharge,
        ];
        for projectile_type in all {
            let resolved = ProjectileConfig::for_type(projectile_type);
            assert_eq!(
                resolved.projectile_type, projectile_type,
                "{projectile_type:?} resolved to a config tagged as something else"
            );
        }
    }

    /// Regression: `calculate_drag` picked water density for every torpedo,
    /// but it is the AIR integrator — a torpedo in flight was decelerated by
    /// sea water. The medium belongs to the integrator, not to the round.
    #[test]
    fn a_torpedo_in_air_drags_as_air_not_as_water() {
        let calculator = BallisticsCalculator::new(BallisticsConfig::default());
        let torpedo = ProjectileConfig::for_type(ProjectileType::Torpedo);
        let speed = 100.0;
        let expected = calculator.drag_in_medium(speed, &torpedo, calculator.config.air_density);
        assert!(
            (calculator.calculate_drag(speed, &torpedo) - expected).abs() < 1e-3,
            "air drag used the wrong medium: {} vs {expected}",
            calculator.calculate_drag(speed, &torpedo)
        );
        assert!(
            calculator.calculate_drag(speed, &torpedo)
                < calculator.calculate_drag_underwater(speed, &torpedo),
            "air drag must be far below the underwater drag"
        );
    }

    /// The declared values are distinct per type, so a wrong arm cannot pass by
    /// accident.
    #[test]
    fn distinct_types_have_distinct_damage() {
        let cannon = ProjectileConfig::for_type(ProjectileType::Cannonball).damage;
        let ap = ProjectileConfig::for_type(ProjectileType::ArmorPiercing).damage;
        let torpedo = ProjectileConfig::for_type(ProjectileType::Torpedo).damage;
        let depth = ProjectileConfig::for_type(ProjectileType::DepthCharge).damage;
        assert!(cannon != ap && ap != torpedo && torpedo != depth);
        assert_eq!(ap, 200.0);
        assert_eq!(depth, 300.0);
    }

    /// `for_type` must agree with the named constructor it dispatches to, or the
    /// lookup becomes a second, drifting source of truth.
    #[test]
    fn for_type_agrees_with_the_named_constructors() {
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::Cannonball).damage,
            ProjectileConfig::cannonball().damage
        );
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::Torpedo).penetration,
            ProjectileConfig::torpedo().penetration
        );
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::DepthCharge).explosion_radius,
            ProjectileConfig::depth_charge().explosion_radius
        );
    }

    /// Stage II: `time_to_entry` is a number of SECONDS, compared against the
    /// caller's `dt`. It used to be compared against the bare literal `1.0`,
    /// so a crossing half a second away was "this tick" and the tick then
    /// multiplied that number by `dt` again. Passing `dt` into the query makes
    /// the unit part of the contract, and this test pins both ends of it.
    #[test]
    fn a_water_crossing_is_bounded_by_the_step_not_by_one_second() {
        let calculator = BallisticsCalculator::new(BallisticsConfig::default());
        let dt = rfs_core::time::FIXED_DT;
        let falling = Vec3f::new(0.0, -1.0, 0.0);

        // Half a second is well outside one 1/30 s step. The old `time < 1.0`
        // test accepted it as an entry.
        assert!(
            calculator
                .check_water_entry(Vec3f::new(0.0, 0.5, 0.0), falling, 0.0, dt)
                .is_none(),
            "a crossing after the whole tick was reported as an entry"
        );

        let crossing = dt * 0.25;
        let entry = calculator
            .check_water_entry(Vec3f::new(0.0, crossing, 0.0), falling, 0.0, dt)
            .expect("a crossing inside the step was missed");
        assert!(
            (entry.time_to_entry - crossing).abs() < 1e-6,
            "time_to_entry={} was not seconds (expected {crossing})",
            entry.time_to_entry
        );
        assert!(
            entry.entry_position.y.abs() < 1e-6,
            "the crossing point was not on the surface: {:?}",
            entry.entry_position
        );
    }

    /// Stage II: both ballistic roots must be reachable. The old solver chose
    /// between them with `angle1 < angle2`, but the `+` root is always larger,
    /// so the high arc could never win; it also rejected every negative angle,
    /// which made a downhill target unsolvable.
    #[test]
    fn both_ballistic_arcs_hit_the_target_with_the_low_one_first() {
        let calculator = BallisticsCalculator::new(BallisticsConfig::default());
        let range = 1000.0_f32;
        let from = Vec3f::ZERO;
        let to = Vec3f::new(range, 0.0, 0.0);

        let arcs = calculator.solve_ballistic_arcs(from, to, ProjectileType::Cannonball);
        assert_eq!(arcs.len(), 2, "only one arc was reachable: {arcs:?}");
        assert_eq!(arcs[0].arc, BallisticArc::Low);
        assert_eq!(arcs[1].arc, BallisticArc::High);
        assert!(arcs[0].pitch < arcs[1].pitch);

        for solution in &arcs {
            let cos = solution.pitch.cos();
            let predicted_y = range * solution.pitch.tan()
                - GRAVITY * range * range
                    / (2.0 * solution.initial_velocity * solution.initial_velocity * cos * cos);
            assert!(
                predicted_y.abs() < 2.0,
                "{:?} arc missed the target vertically by {} m",
                solution.arc,
                predicted_y
            );
            // The target sits on +X, so the fleet bearing is +90° (atan2(x, z))
            // and the solution's own direction must point at it. The old
            // convention was atan2(z, x) and this test pinned yaw ≈ 0, i.e. a
            // shot aimed at +Z for a target dead ahead on +X.
            assert!(
                (solution.yaw - core::f32::consts::FRAC_PI_2).abs() < 1e-4,
                "{:?} arc aimed off the target's bearing: yaw {}",
                solution.arc,
                solution.yaw
            );
            let direction = solution.direction();
            assert!(
                direction.x > 0.0 && direction.z.abs() < 1e-3,
                "{:?} arc's direction does not point at +X: {direction:?}",
                solution.arc
            );
        }
    }

    #[test]
    fn downhill_targets_have_a_solution_and_unreachable_targets_have_none() {
        let calculator = BallisticsCalculator::new(BallisticsConfig::default());
        let downhill = calculator.solve_ballistic_arcs(
            Vec3f::ZERO,
            Vec3f::new(1000.0, -100.0, 0.0),
            ProjectileType::Cannonball,
        );
        assert!(
            downhill.iter().any(|solution| solution.pitch < 0.0),
            "a downhill target had no downward arc: {downhill:?}"
        );
        for solution in &downhill {
            if solution.pitch < 0.0 {
                assert_eq!(
                    solution.max_height, 0.0,
                    "a descending arc reported an apex above the muzzle"
                );
            }
        }

        let unreachable = calculator.solve_ballistic_arcs(
            Vec3f::ZERO,
            Vec3f::new(100_000.0, 0.0, 0.0),
            ProjectileType::Cannonball,
        );
        assert!(
            unreachable.is_empty(),
            "a target well past the muzzle's range produced {unreachable:?}"
        );
    }

    /// Explosive shells and depth charges blast; solid shot does not. The old
    /// `main.rs` hardcoded 5.0 for ExplosiveShell and 0.0 for everything else,
    /// which disagreed with the config on both counts.
    #[test]
    fn blast_radius_comes_from_the_type() {
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::ExplosiveShell).explosion_radius,
            10.0
        );
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::DepthCharge).explosion_radius,
            25.0
        );
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::Cannonball).explosion_radius,
            0.0
        );
        assert_eq!(
            ProjectileConfig::for_type(ProjectileType::Torpedo).explosion_radius,
            20.0
        );
    }
}
