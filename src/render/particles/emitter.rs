//! Particle Emitter
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::particle::Particle;
use glam::{Vec2, Vec3, Vec4};
use std::time::Duration;

/// Emitter shape
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmitterShape {
    #[default]
    Point,
    Sphere,
    Box,
    Cylinder,
    Cone,
    Line,
    Circle,
}

/// Particle emitter configuration
#[derive(Debug, Clone)]
pub struct ParticleEmitterConfig {
    pub name: String,
    pub max_particles: u32,
    pub emission_rate: f32,
    pub particle_lifetime: f32,
    pub particle_lifetime_variation: f32,
    pub particle_size: Vec2,
    pub particle_size_variation: Vec2,
    pub particle_color: Vec4,
    pub particle_color_variation: Vec4,
    pub particle_velocity: Vec3,
    pub particle_velocity_variation: Vec3,
    pub emitter_shape: EmitterShape,
    pub emitter_size: Vec3,
    pub gravity: Vec3,
    pub drag: f32,
    pub rotation_speed: f32,
    pub rotation_speed_variation: f32,
    pub loop_emission: bool,
    pub duration: f32,
    pub burst_count: u32,
    pub burst_interval: f32,
    pub texture_index: u32,
    /// Requested blend mode for this emitter's particles.
    ///
    /// The emitter itself never blends - it produces particle data. The
    /// drawing pass chooses the pipeline, so this is data for that consumer;
    /// until it reads it, the pass's single pipeline decides.
    pub blend_mode: crate::render::materials::material::BlendMode,
}

impl ParticleEmitterConfig {
    /// Clamp every numeric knob into a usable range, returning whether
    /// anything changed.
    ///
    /// The fields are public and mutable after construction, and the update
    /// path feeds them straight into ranges, accumulators and divisions: a
    /// NaN variation panicked inside `rand`, a negative lifetime made a
    /// particle die on birth, an infinite rate left a permanent backlog. The
    /// emitter sanitises at construction and once per update, so a later
    /// `config_mut` edit cannot poison it.
    pub fn sanitize(&mut self) -> bool {
        let mut changed = false;
        let mut fix = |value: &mut f32, min: f32| {
            let clamped = if value.is_finite() {
                value.max(min)
            } else if min == f32::MIN {
                // A signed quantity (velocity, gravity, spin): its neutral
                // value is zero, not the most negative float.
                0.0
            } else {
                // NaN and +/-inf are not ranges or rates. Infinity is only
                // meaningful for `duration`, handled below.
                min
            };
            if *value != clamped {
                *value = clamped;
                changed = true;
            }
        };
        fix(&mut self.emission_rate, 0.0);
        fix(&mut self.particle_lifetime, 0.0);
        fix(&mut self.particle_lifetime_variation, 0.0);
        fix(&mut self.particle_size.x, 0.0);
        fix(&mut self.particle_size.y, 0.0);
        fix(&mut self.particle_size_variation.x, 0.0);
        fix(&mut self.particle_size_variation.y, 0.0);
        fix(&mut self.particle_color.x, 0.0);
        fix(&mut self.particle_color.y, 0.0);
        fix(&mut self.particle_color.z, 0.0);
        fix(&mut self.particle_color.w, 0.0);
        fix(&mut self.particle_color_variation.x, 0.0);
        fix(&mut self.particle_color_variation.y, 0.0);
        fix(&mut self.particle_color_variation.z, 0.0);
        fix(&mut self.particle_color_variation.w, 0.0);
        fix(&mut self.particle_velocity.x, f32::MIN);
        fix(&mut self.particle_velocity.y, f32::MIN);
        fix(&mut self.particle_velocity.z, f32::MIN);
        fix(&mut self.particle_velocity_variation.x, 0.0);
        fix(&mut self.particle_velocity_variation.y, 0.0);
        fix(&mut self.particle_velocity_variation.z, 0.0);
        fix(&mut self.emitter_size.x, 0.0);
        fix(&mut self.emitter_size.y, 0.0);
        fix(&mut self.emitter_size.z, 0.0);
        fix(&mut self.gravity.x, f32::MIN);
        fix(&mut self.gravity.y, f32::MIN);
        fix(&mut self.gravity.z, f32::MIN);
        fix(&mut self.drag, 0.0);
        fix(&mut self.rotation_speed, f32::MIN);
        fix(&mut self.rotation_speed_variation, 0.0);
        fix(&mut self.burst_interval, 0.0);
        // After the closure's last use: it borrows `changed` until here.
        // Duration may be infinite ("never ends"); only NaN and negative
        // values are broken.
        if self.duration.is_nan() || self.duration < 0.0 {
            self.duration = 0.0;
            changed = true;
        }
        changed
    }
}

impl Default for ParticleEmitterConfig {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            max_particles: 1000,
            emission_rate: 10.0,
            particle_lifetime: 1.0,
            particle_lifetime_variation: 0.2,
            particle_size: Vec2::new(0.1, 0.1),
            particle_size_variation: Vec2::ZERO,
            particle_color: Vec4::ONE,
            particle_color_variation: Vec4::ZERO,
            particle_velocity: Vec3::ZERO,
            particle_velocity_variation: Vec3::ZERO,
            emitter_shape: EmitterShape::Point,
            emitter_size: Vec3::ONE,
            gravity: Vec3::ZERO,
            drag: 0.0,
            rotation_speed: 0.0,
            rotation_speed_variation: 0.0,
            loop_emission: true,
            duration: f32::INFINITY,
            burst_count: 0,
            burst_interval: 0.0,
            texture_index: 0,
            blend_mode: crate::render::materials::material::BlendMode::Alpha,
        }
    }
}

/// Particle emitter
pub struct ParticleEmitter {
    config: ParticleEmitterConfig,
    particles: Vec<Particle>,
    active_particles: Vec<usize>,
    free_particles: Vec<usize>,
    position: Vec3,
    rotation: Vec3,
    scale: Vec3,
    time: f32,
    active: bool,
    emitting: bool,
    particles_emitted: u32,
    emission_accumulator: f32,
    /// Time since the last burst fired. Bug №236: `burst_count`/`burst_interval`
    /// were declared in the config and never read.
    burst_timer: f32,
    /// Bursts fired since `new`/`reset` (diagnostics for the schedule above).
    bursts_fired: u32,
    /// Stable identity of this emitter. Bug №235: `Particle::emitter_id` used
    /// to carry the pool slot, so a reshuffled pool re-pointed particles at
    /// another emitter.
    emitter_id: u32,
}

/// Bug №235: ids belong to emitters, not to pool slots, and must survive pool
/// reshuffles; the atomic makes them unique across the process.
static NEXT_EMITTER_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl ParticleEmitter {
    pub fn new(config: ParticleEmitterConfig) -> Self {
        Self::with_id(
            config,
            NEXT_EMITTER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
    }

    fn with_id(mut config: ParticleEmitterConfig, emitter_id: u32) -> Self {
        let _ = config.sanitize();
        let mut particles = Vec::with_capacity(config.max_particles as usize);
        for _ in 0..config.max_particles {
            particles.push(Particle {
                emitter_id,
                ..Default::default()
            });
        }

        let free_particles: Vec<usize> = (0..config.max_particles as usize).collect();

        Self {
            config,
            particles,
            active_particles: Vec::new(),
            free_particles,
            position: Vec3::ZERO,
            rotation: Vec3::ZERO,
            scale: Vec3::ONE,
            time: 0.0,
            active: true,
            emitting: true,
            particles_emitted: 0,
            emission_accumulator: 0.0,
            burst_timer: 0.0,
            bursts_fired: 0,
            emitter_id,
        }
    }

    pub fn config(&self) -> &ParticleEmitterConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut ParticleEmitterConfig {
        &mut self.config
    }

    pub fn set_position(&mut self, position: Vec3) {
        self.position = position;
    }

    pub fn set_rotation(&mut self, rotation: Vec3) {
        self.rotation = rotation;
    }

    pub fn set_scale(&mut self, scale: Vec3) {
        self.scale = scale;
    }

    pub fn position(&self) -> Vec3 {
        self.position
    }

    pub fn rotation(&self) -> Vec3 {
        self.rotation
    }

    pub fn scale(&self) -> Vec3 {
        self.scale
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    pub fn is_emitting(&self) -> bool {
        self.emitting
    }

    pub fn set_emitting(&mut self, emitting: bool) {
        self.emitting = emitting;
    }

    pub fn particle_count(&self) -> u32 {
        self.active_particles.len() as u32
    }

    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    /// Only live particles, in draw order (fixes GPU upload of dead pool entries).
    pub fn live_particles(&self) -> Vec<Particle> {
        self.active_particles
            .iter()
            .map(|&i| self.particles[i])
            .collect()
    }

    pub fn update(&mut self, delta_time: Duration) {
        if !self.active {
            return;
        }

        // The config is public and mutable: a later edit must not be able to
        // feed NaN into a range or a division.
        let _ = self.config.sanitize();
        let delta_seconds = delta_time.as_secs_f32();
        if !delta_seconds.is_finite() || delta_seconds < 0.0 {
            return;
        }
        self.time += delta_seconds;

        // The config is public and mutable: a NaN gravity or drag would turn
        // every particle's velocity into NaN on this frame. Treat a broken
        // value as zero instead.
        let gravity = if self.config.gravity.is_finite() {
            self.config.gravity
        } else {
            Vec3::ZERO
        };
        let drag = if self.config.drag.is_finite() {
            self.config.drag.max(0.0)
        } else {
            0.0
        };

        // Update existing particles
        for &index in &self.active_particles {
            let particle = &mut self.particles[index];
            particle.update(delta_time);

            // Apply gravity and drag
            particle.velocity += gravity * delta_seconds;
            // Bug №185: this was `velocity *= 1.0 - drag * dt`. Drag is
            // applied per *second*, so a hitch (or a low frame rate) easily
            // pushed `drag * dt` past 1, the factor went negative, and the
            // velocity flipped sign and grew without bound — particles
            // accelerated away instead of settling. Clamping the factor to
            // [0, 1] makes drag monotone: a frame can at most remove all
            // velocity, never reverse it.
            let drag_factor = (1.0 - drag * delta_seconds).clamp(0.0, 1.0);
            particle.velocity *= drag_factor;

            // If particle is dead, move it to free list
            if !particle.is_alive() {
                // Note: We can't modify active_particles while iterating
                // This is handled after the loop
            }
        }

        // Remove dead particles and return them to the free list (the pool
        // must recycle, otherwise the emitter dies after max_particles).
        let mut died = Vec::new();
        self.active_particles.retain(|&index| {
            if self.particles[index].is_alive() {
                true
            } else {
                died.push(index);
                false
            }
        });
        self.free_particles.extend(died);

        // Emit new particles with fractional accumulator (small rates like
        // 10/s at 60 FPS emit 0.16/frame — truncation without accumulator
        // would never spawn).
        let emission_rate = if self.config.emission_rate.is_finite() {
            self.config.emission_rate.max(0.0)
        } else {
            0.0
        };
        if self.emitting && (self.config.loop_emission || self.time < self.config.duration) {
            self.emission_accumulator += emission_rate * delta_seconds;
            // The accumulator is a fraction plus a whole count. A huge frame
            // must not leave an unbounded whole part behind (the `as u32`
            // saturates, but the subtraction then keeps a giant backlog for
            // every later frame): spend at most the free pool and drop the
            // rest.
            let free = self.free_particles.len() as u32;
            let mut particles_to_emit = self.emission_accumulator as u32;
            self.emission_accumulator -= particles_to_emit as f32;
            if particles_to_emit > free {
                particles_to_emit = free;
                self.emission_accumulator = 0.0;
            }

            for _ in 0..particles_to_emit {
                self.emit_particle();
            }
        }

        // Bug №236: `burst_count`/`burst_interval` were declared in the
        // config and never read — a scripted burst schedule silently emitted
        // nothing. A burst fires on its own timer, independent of the
        // continuous emission window, and stops when the emitter stops.
        if self.emitting && self.config.burst_count > 0 && self.config.burst_interval.is_finite() {
            let interval = self.config.burst_interval.max(0.001);
            self.burst_timer += delta_seconds;
            // Catch up at most this many bursts per frame. A long hitch (or a
            // tiny interval) used to run the `while` thousands of times in one
            // update; the backlog is dropped instead of being paid forever.
            const MAX_BURSTS_PER_UPDATE: u32 = 8;
            let mut fired = 0;
            while self.burst_timer >= interval && fired < MAX_BURSTS_PER_UPDATE {
                self.burst_timer -= interval;
                self.burst(self.config.burst_count);
                self.bursts_fired = self.bursts_fired.saturating_add(1);
                fired += 1;
            }
            if fired == MAX_BURSTS_PER_UPDATE {
                self.burst_timer = self.burst_timer.min(interval);
            }
        }
    }

    fn emit_particle(&mut self) {
        // The pool is the authority, not the config: `config_mut` can raise
        // `max_particles` after the pool was sized, and an out-of-range free
        // index used to panic on `self.particles[index]` below.
        let index = loop {
            match self.free_particles.pop() {
                Some(index) if index < self.particles.len() => break index,
                Some(_) => continue,
                None => return,
            }
        };
        let mut rng = rand::thread_rng();

        // Bug №234: `set_scale` wrote a value nothing read — the emission
        // volume never grew with the emitter. The random shape offset is a
        // local quantity and must scale with the emitter.
        // Compute values before taking a mutable borrow of `particles`
        let position = self.position + self.scale * self.get_random_position_in_shape(&mut rng);
        let velocity = self.config.particle_velocity + self.get_random_velocity(&mut rng);
        let size = self.config.particle_size + self.get_random_size(&mut rng);
        let color = self.config.particle_color + self.get_random_color(&mut rng);
        let max_lifetime = self.config.particle_lifetime + self.get_random_lifetime(&mut rng);
        let rotation = self.rotation.x;
        let rotation_speed = self.config.rotation_speed + self.get_random_rotation_speed(&mut rng);
        let texture_index = self.config.texture_index;

        let particle = &mut self.particles[index];

        // Initialize particle
        particle.position = position;
        particle.velocity = velocity;
        particle.size = size;
        particle.color = color;
        particle.lifetime = 0.0;
        particle.max_lifetime = max_lifetime;
        particle.rotation = rotation;
        particle.rotation_speed = rotation_speed;
        particle.texture_index = texture_index;
        // Bug №235: the id used to be the pool slot, so it changed on every
        // respawn and one emitter's particles carried many different ids.
        particle.emitter_id = self.emitter_id;

        self.active_particles.push(index);
        self.particles_emitted += 1;
    }

    fn get_random_position_in_shape(&self, rng: &mut impl rand::Rng) -> Vec3 {
        match self.config.emitter_shape {
            EmitterShape::Point => Vec3::ZERO,
            EmitterShape::Sphere => {
                let radius = Self::extent(self.config.emitter_size.x);
                if radius <= 0.0 {
                    return Vec3::ZERO;
                }
                // Uniform INSIDE the sphere. The old formula always used the
                // full radius (a shell) and spread points unevenly (uniform
                // phi clusters them at the poles). Uniform direction times a
                // radius distributed as cbrt(u) is uniform in volume.
                let z: f32 = rng.gen_range(-1.0..1.0);
                let angle: f32 = rng.gen_range(0.0..2.0 * std::f32::consts::PI);
                let ring = (1.0 - z * z).max(0.0).sqrt();
                let radial: f32 = rng.gen_range(0.0..1.0_f32).cbrt();
                Vec3::new(ring * angle.cos(), z, ring * angle.sin()) * radius * radial
            }
            EmitterShape::Box => {
                // Bug №189: `gen_range(-s..s)` with s == 0.0 is an empty range
                // that panics on a path the default configuration can reach. A
                // zero extent must sample to (almost) zero, not abort.
                let hx = self.config.emitter_size.x.abs().max(0.001);
                let hy = self.config.emitter_size.y.abs().max(0.001);
                let hz = self.config.emitter_size.z.abs().max(0.001);
                Vec3::new(
                    rng.gen_range(-hx..hx),
                    rng.gen_range(-hy..hy),
                    rng.gen_range(-hz..hz),
                )
            }
            EmitterShape::Cone => {
                // Cone along +Y with base radius emitter_size.x, height emitter_size.y.
                let height = Self::extent(self.config.emitter_size.y).max(0.001);
                let base = Self::extent(self.config.emitter_size.x);
                let h: f32 = rng.gen_range(0.0..height);
                let r = base * (h / height);
                let theta: f32 = rng.gen_range(0.0..2.0 * std::f32::consts::PI);
                let rr: f32 = rng.gen_range(0.0..r.max(0.001));
                Vec3::new(rr * theta.cos(), h, rr * theta.sin())
            }
            EmitterShape::Cylinder => {
                let theta: f32 = rng.gen_range(0.0..2.0 * std::f32::consts::PI);
                let rr: f32 =
                    rng.gen_range(0.0..Self::extent(self.config.emitter_size.x).max(0.001));
                // Bug №189: the height range is empty when the extent is 0.0.
                let hy = Self::extent(self.config.emitter_size.y).max(0.001);
                let h: f32 = rng.gen_range(-hy..hy);
                Vec3::new(rr * theta.cos(), h, rr * theta.sin())
            }
            EmitterShape::Line => {
                let t: f32 = rng.gen_range(-1.0..1.0);
                Vec3::new(
                    Self::extent(self.config.emitter_size.x),
                    Self::extent(self.config.emitter_size.y),
                    Self::extent(self.config.emitter_size.z),
                ) * t
            }
            EmitterShape::Circle => {
                let theta: f32 = rng.gen_range(0.0..2.0 * std::f32::consts::PI);
                let rr: f32 =
                    rng.gen_range(0.0..Self::extent(self.config.emitter_size.x).max(0.001));
                Vec3::new(rr * theta.cos(), 0.0, rr * theta.sin())
            }
        }
    }

    fn get_random_velocity(&self, rng: &mut impl rand::Rng) -> Vec3 {
        let vx = Self::safe_range(rng, self.config.particle_velocity_variation.x);
        let vy = Self::safe_range(rng, self.config.particle_velocity_variation.y);
        let vz = Self::safe_range(rng, self.config.particle_velocity_variation.z);
        Vec3::new(vx, vy, vz)
    }

    fn get_random_size(&self, rng: &mut impl rand::Rng) -> Vec2 {
        let sx = Self::safe_range(rng, self.config.particle_size_variation.x);
        let sy = Self::safe_range(rng, self.config.particle_size_variation.y);
        Vec2::new(sx, sy)
    }

    fn get_random_color(&self, rng: &mut impl rand::Rng) -> Vec4 {
        let cx = Self::safe_range(rng, self.config.particle_color_variation.x);
        let cy = Self::safe_range(rng, self.config.particle_color_variation.y);
        let cz = Self::safe_range(rng, self.config.particle_color_variation.z);
        let cw = Self::safe_range(rng, self.config.particle_color_variation.w);
        Vec4::new(cx, cy, cz, cw)
    }

    fn get_random_lifetime(&self, rng: &mut impl rand::Rng) -> f32 {
        Self::safe_range(rng, self.config.particle_lifetime_variation)
    }

    fn get_random_rotation_speed(&self, rng: &mut impl rand::Rng) -> f32 {
        Self::safe_range(rng, self.config.rotation_speed_variation)
    }

    fn safe_range(rng: &mut impl rand::Rng, variation: f32) -> f32 {
        // `gen_range(-NaN..NaN)` (and an infinite bound) panics inside rand:
        // a non-finite variation is not a range, it is a broken config, and
        // the honest answer is no variation.
        if !variation.is_finite() || variation <= 0.0 {
            0.0
        } else {
            rng.gen_range(-variation..variation)
        }
    }

    /// A finite, non-negative extent: the shapes use it as a half-size and a
    /// range bound, and NaN would poison every sampled position.
    fn extent(value: f32) -> f32 {
        if value.is_finite() {
            value.abs()
        } else {
            0.0
        }
    }

    /// Reset the emitter
    pub fn reset(&mut self) {
        self.time = 0.0;
        self.active_particles.clear();
        self.free_particles.clear();
        // Bug №236: a reset starts a fresh run — the leftover fractional
        // emission charge and the burst timer of the old run would fire
        // within the first tick of the new one.
        self.emission_accumulator = 0.0;
        self.burst_timer = 0.0;
        self.bursts_fired = 0;

        // The pool's length, not the config's: the two can differ once the
        // public config was edited, and the pool is what the indices address.
        for i in 0..self.particles.len() {
            self.free_particles.push(i);
        }

        self.particles_emitted = 0;
    }

    /// Burst emit particles
    pub fn burst(&mut self, count: u32) {
        for _ in 0..count.min(self.free_particles.len() as u32) {
            self.emit_particle();
        }
    }
}

impl Default for ParticleEmitter {
    fn default() -> Self {
        Self::new(ParticleEmitterConfig::default())
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn growing_the_config_after_creation_does_not_panic() {
        let mut emitter = ParticleEmitter::new(ParticleEmitterConfig {
            max_particles: 4,
            emission_rate: 0.0,
            ..Default::default()
        });
        // A caller edits the public config; the pool is still four entries.
        emitter.config_mut().max_particles = 8;
        emitter.reset();
        emitter.burst(8);
        assert!(
            emitter.particle_count() <= 4,
            "the pool is the authority, got {}",
            emitter.particle_count()
        );
    }
}

/// Particle emitter builder
pub struct ParticleEmitterBuilder {
    config: ParticleEmitterConfig,
}

impl ParticleEmitterBuilder {
    pub fn new(name: &str) -> Self {
        Self {
            config: ParticleEmitterConfig {
                name: name.to_string(),
                ..Default::default()
            },
        }
    }

    pub fn max_particles(mut self, count: u32) -> Self {
        self.config.max_particles = count;
        self
    }

    pub fn emission_rate(mut self, rate: f32) -> Self {
        self.config.emission_rate = rate;
        self
    }

    pub fn particle_lifetime(mut self, lifetime: f32) -> Self {
        self.config.particle_lifetime = lifetime;
        self
    }

    pub fn particle_size(mut self, size: Vec2) -> Self {
        self.config.particle_size = size;
        self
    }

    pub fn particle_color(mut self, color: Vec4) -> Self {
        self.config.particle_color = color;
        self
    }

    pub fn particle_velocity(mut self, velocity: Vec3) -> Self {
        self.config.particle_velocity = velocity;
        self
    }

    pub fn gravity(mut self, gravity: Vec3) -> Self {
        self.config.gravity = gravity;
        self
    }

    pub fn emitter_shape(mut self, shape: EmitterShape) -> Self {
        self.config.emitter_shape = shape;
        self
    }

    pub fn emitter_size(mut self, size: Vec3) -> Self {
        self.config.emitter_size = size;
        self
    }

    pub fn loop_emission(mut self, loop_emission: bool) -> Self {
        self.config.loop_emission = loop_emission;
        self
    }

    pub fn duration(mut self, duration: f32) -> Self {
        self.config.duration = duration;
        self
    }

    pub fn texture_index(mut self, index: u32) -> Self {
        self.config.texture_index = index;
        self
    }

    pub fn build(self) -> ParticleEmitter {
        ParticleEmitter::new(self.config)
    }
}

#[cfg(test)]
mod bug_234_235_236_189 {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::Duration;

    fn burst_config(rate: f32) -> ParticleEmitterConfig {
        let mut config = ParticleEmitterConfig::default();
        config.emission_rate = rate;
        config.burst_count = 7;
        config.burst_interval = 0.1;
        config
    }

    // Bug №234: set_scale wrote a value emit_particle never read.
    #[test]
    fn emitter_scale_grows_the_emission_volume() {
        let mut config = ParticleEmitterConfig::default();
        config.max_particles = 400;
        config.emission_rate = 40_000.0;
        config.emitter_shape = EmitterShape::Box;
        config.emitter_size = Vec3::new(1.0, 1.0, 1.0);

        let mut emitter = ParticleEmitter::new(config);
        emitter.set_scale(Vec3::new(5.0, 5.0, 5.0));
        emitter.update(Duration::from_millis(1));

        let mut max_offset = 0.0_f32;
        let mut min_offset = f32::MAX;
        for particle in emitter.live_particles() {
            let offset = (particle.position - emitter.position()).length();
            max_offset = max_offset.max(offset);
            min_offset = min_offset.min(offset);
        }
        // The unscaled box reaches sqrt(3) ~1.73; with the scale applied the
        // same shape reaches 5·sqrt(3) ~8.66. A value past the unscaled
        // envelope proves the scale is read at all.
        assert!(
            max_offset > 2.5,
            "largest offset {max_offset} — the scale never grew the volume (RED \
             of №234 stays under 1.74)"
        );
        // ...and nothing may leave the scaled envelope.
        assert!(
            max_offset <= 5.0 * 3.0f32.sqrt() + 0.1,
            "offset {max_offset} is outside the scaled box"
        );
    }

    // Bug №235: particles carried the pool slot as their emitter_id, and
    // one emitter's particles disagreed about who emitted them.
    #[test]
    fn all_particles_of_one_emitter_share_one_stable_id() {
        let mut emitter = ParticleEmitter::default();
        emitter.update(Duration::from_millis(200));

        let live = emitter.live_particles();
        assert!(!live.is_empty(), "the default config must spawn particles");
        let ids: BTreeSet<u32> = live.iter().map(|p| p.emitter_id).collect();
        assert_eq!(ids.len(), 1, "one emitter must own one id, got {ids:?}");
        assert_eq!(*ids.iter().next().unwrap(), emitter.emitter_id);
    }

    // Bug №236: burst_count/burst_interval were never read in update.
    #[test]
    fn burst_schedule_fires_on_its_interval() {
        let mut emitter = ParticleEmitter::new(burst_config(0.0));
        assert_eq!(emitter.particle_count(), 0);

        emitter.update(Duration::from_millis(100));
        assert_eq!(
            emitter.particle_count(),
            7,
            "the first interval fires a burst"
        );
        emitter.update(Duration::from_millis(100));
        assert_eq!(
            emitter.particle_count(),
            14,
            "the second interval fires again"
        );
    }

    #[test]
    fn reset_clears_the_burst_schedule() {
        let mut emitter = ParticleEmitter::new(burst_config(0.0));
        emitter.update(Duration::from_millis(100));
        assert_eq!(emitter.particle_count(), 7);

        emitter.reset();
        assert_eq!(emitter.particle_count(), 0);

        // Half an interval after the reset the schedule has not fired yet; a
        // carry-over timer from the old run would have.
        emitter.update(Duration::from_millis(95));
        assert_eq!(
            emitter.particle_count(),
            0,
            "the reset must clear the burst timer"
        );
        emitter.update(Duration::from_millis(5));
        assert_eq!(emitter.particle_count(), 7, "then the next interval fires");
    }

    #[test]
    fn bursts_respect_set_emitting_false() {
        let mut config = burst_config(0.0);
        config.max_particles = 5; // the burst clamp holds: 7 requested, 5 free
        let mut emitter = ParticleEmitter::new(config);

        emitter.set_emitting(false);
        emitter.update(Duration::from_millis(100));
        assert_eq!(
            emitter.particle_count(),
            0,
            "a stopped emitter must not burst"
        );
    }

    // Bug №189: zero extents reached gen_range(-0..0), which panics.
    #[test]
    fn zero_sized_box_and_cylinder_configs_spawn_without_panic() {
        for shape in [EmitterShape::Box, EmitterShape::Cylinder] {
            let mut config = ParticleEmitterConfig::default();
            config.max_particles = 100;
            config.emission_rate = 100.0;
            config.emitter_shape = shape;
            config.emitter_size = Vec3::ZERO;

            let mut emitter = ParticleEmitter::new(config);
            emitter.update(Duration::from_millis(16));
            assert!(
                emitter.particle_count() > 0,
                "shape {shape:?} must still spawn with zero extents"
            );
        }
    }

    #[test]
    fn default_config_spawns_without_panic() {
        let mut emitter = ParticleEmitter::default();
        emitter.update(Duration::from_millis(200));
        assert_eq!(
            emitter.particle_count(),
            2,
            "rate 10/s over 0.2 s must spawn 2 particles"
        );
    }

    /// A non-finite variation is not a range: `gen_range(-NaN..NaN)` panics
    /// inside rand. It must read as "no variation".
    #[test]
    fn non_finite_variations_do_not_panic() {
        let mut config = ParticleEmitterConfig::default();
        config.max_particles = 64;
        config.emission_rate = 100.0;
        config.particle_velocity_variation = Vec3::splat(f32::NAN);
        config.particle_size_variation = Vec2::splat(f32::INFINITY);
        config.particle_color_variation = Vec4::splat(f32::NAN);
        config.particle_lifetime_variation = f32::NAN;
        config.rotation_speed_variation = f32::INFINITY;
        config.gravity = Vec3::splat(f32::NAN);
        config.drag = f32::NAN;

        let mut emitter = ParticleEmitter::new(config);
        emitter.update(Duration::from_millis(16));
        assert!(emitter.particle_count() > 0);
        for particle in emitter.live_particles() {
            assert!(particle.position.is_finite());
            assert!(particle.velocity.is_finite());
            assert!(particle.color.is_finite());
        }
    }

    /// The sphere used to sample only its shell, unevenly. Uniform volume
    /// sampling reaches the interior and never leaves the radius.
    #[test]
    fn the_sphere_samples_uniformly_inside_not_only_its_shell() {
        let mut config = ParticleEmitterConfig::default();
        config.max_particles = 500;
        config.emission_rate = 100_000.0;
        config.emitter_shape = EmitterShape::Sphere;
        config.emitter_size = Vec3::splat(2.0);
        let mut emitter = ParticleEmitter::new(config);
        emitter.update(Duration::from_millis(10));

        let live = emitter.live_particles();
        assert!(live.len() > 100);
        let mut inside = 0;
        for particle in &live {
            let distance = particle.position.length();
            assert!(distance <= 2.0 + 1e-4, "left the sphere: {distance}");
            if distance < 1.0 {
                inside += 1;
            }
        }
        assert!(
            inside > 0,
            "every sample sat on the shell: the sphere is not sampled by volume"
        );
    }

    /// A tiny interval and a long frame used to run the burst catch-up loop
    /// thousands of times in one update.
    #[test]
    fn the_burst_catch_up_is_bounded_per_update() {
        let mut config = ParticleEmitterConfig::default();
        config.max_particles = 1000;
        config.emission_rate = 0.0;
        config.burst_count = 1;
        config.burst_interval = 0.001;
        let mut emitter = ParticleEmitter::new(config);
        emitter.update(Duration::from_secs(1));
        assert!(
            emitter.bursts_fired <= 8,
            "one update fired {} bursts",
            emitter.bursts_fired
        );
        // The backlog is dropped, not carried into the next frame forever.
        assert!(emitter.burst_timer <= 0.001 + 1e-6);
    }
}
