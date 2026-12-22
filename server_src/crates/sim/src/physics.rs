use rfs_core::math::{Bounds, Quatf, Transform, Vec3f};
use rfs_core::ocean::{ocean_time, sample as sample_ocean, OceanSpec, SEAWATER_DENSITY_KG_PER_M3};
use serde::{Deserialize, Serialize};

/// Bug №725: the waterline area the hydrostatics integrate buoyancy over.
///
/// This used to be a literal `1000.0` inside `calculate_hydrostatics`, while
/// the mass, the waterline height and the rest all lived in
/// `ShipPhysicsConfig` — so a second ship class (the destroyer exists and is
/// registered) configured everything but got the frigate's waterline. The
/// number is config now; `1000.0` stays as the default so every class file
/// already on disk keeps loading unchanged.
///
/// `DEFAULT_HULL_AREA` (not a `#[serde(default)]` on the field alone) because
/// the derive's default for `f32` is `0.0`, which is the one value a hull area
/// cannot be — that would read as "no buoyancy at all".
/// Fallback waterline area, m², for a class that declares none.
///
/// Derived balance: a 500 t hull floating 5 m deep displaces
/// 500 000 / 1025 ≈ 488 m³, so its waterline area is ≈ 98 m². The historical
/// 1000 was ten times that and made buoyancy ten times the weight: an idle
/// hull was fired up out of the water on the first tick. Classes loaded from
/// disk derive their own value in `from_ship_config`; this is only the
/// default for a hand-built config.
const DEFAULT_HULL_AREA: f32 = 100.0;

/// The `#[serde(default = ...)]` engine the field below names.
fn default_hull_area() -> f32 {
    DEFAULT_HULL_AREA
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipPhysicsConfig {
    pub mass: f32,
    pub inertia_tensor: [f32; 3],
    pub center_of_mass: Vec3f,
    pub center_of_buoyancy: Vec3f,
    pub waterline_height: f32,
    pub drag_coefficient: f32,
    pub angular_drag_coefficient: f32,
    pub rudder_force_coefficient: f32,
    pub max_rudder_angle: f32,
    pub propeller_force_coefficient: f32,
    pub max_propeller_rpm: f32,
    pub wave_response_amplitude: f32,
    pub wave_response_frequency: f32,
    /// Bug №725: the ship's waterline area, in m². A class declares its own;
    /// an older class file without the field loads the historical `1000.0`.
    #[serde(default = "default_hull_area")]
    pub hull_area: f32,
}

impl Default for ShipPhysicsConfig {
    /// Calibrated against the frigate the project actually fields
    /// (≈500 t, ≈90 m), not inherited from history. The reference numbers:
    ///
    /// * **Propulsion**: full ahead is `m·a` = 500 t × 0.5 m/s² = 250 kN. A
    ///   frigate accelerates at a few tenths of a m/s², not the ~40 the
    ///   historical coefficient produced.
    /// * **Drag**: equilibrium at 15 m/s (≈30 kn): `k·v² = 250 kN` gives
    ///   `k ≈ 1111`. The old 0.3 capped nothing (270 N at 30 m/s).
    /// * **Inertia**: yaw `≈ m·L²/12` = 500 000 × 8100 / 12 ≈ 3.4e8 kg·m²;
    ///   roll and pitch from the same hull scale.
    /// * **Rudder**: full helm at 10 m/s is ≈300 kN of side force, which is
    ///   what a frigate's rudder really delivers, with the yaw lever at the
    ///   stern.
    ///
    /// The values are derived, not measured, and the unit tests that pin
    /// motion (speed build-up, turn, heave) are what keep them honest.
    fn default() -> Self {
        Self {
            mass: 500000.0,
            inertia_tensor: [80000000.0, 340000000.0, 80000000.0],
            center_of_mass: Vec3f::new(0.0, -2.0, 0.0),
            center_of_buoyancy: Vec3f::new(0.0, -5.0, 0.0),
            waterline_height: 5.0,
            drag_coefficient: 1111.0,
            angular_drag_coefficient: 20000000.0,
            rudder_force_coefficient: 5000.0,
            max_rudder_angle: 35.0_f32.to_radians(),
            propeller_force_coefficient: 1250.0,
            max_propeller_rpm: 200.0,
            wave_response_amplitude: 0.5,
            wave_response_frequency: 0.5,
            hull_area: DEFAULT_HULL_AREA,
        }
    }
}

impl ShipPhysicsConfig {
    /// Bug №743: derive the physics config from the ship class the loader
    /// declared. Four numbers travel in the class JSON today — mass, center
    /// of mass, center of buoyancy, waterline height — and they land here
    /// unchanged; the engine/wave/inertia numbers still come from the
    /// `Default` above until a class file grows its own section.
    ///
    /// The hull area is DERIVED, not defaulted: a hull rests level when the
    /// displaced water weighs as much as the hull, `m = draft·area·ρ`, and at
    /// the fleet pose (y = 0) the submerged depth IS the waterline height —
    /// so `area := m/(ρ·waterline)` makes the pose an equilibrium instead of
    /// a launch cannon. When a class file starts declaring `hull_area`
    /// explicitly (№725 prepared the field), that number wins here by
    /// overwriting the field after this constructor returns.
    pub fn from_ship_config(config: &rfs_ship::ship::ShipConfig) -> Self {
        let mut physics = Self::default();
        let mass = if config.mass.is_finite() && config.mass > 0.0 {
            config.mass
        } else {
            // Same policy as integrate's ballast: broken numbers read as
            // something small and harmless, never as a cannon or a NaN.
            physics.mass
        };
        physics.mass = mass;

        let waterline = if config.waterline_height.is_finite() && config.waterline_height > 0.01 {
            config.waterline_height
        } else {
            physics.waterline_height
        };
        physics.waterline_height = waterline;

        if config.center_of_mass.is_finite() {
            physics.center_of_mass = config.center_of_mass;
        }
        if config.center_of_buoyancy.is_finite() {
            physics.center_of_buoyancy = config.center_of_buoyancy;
        }
        // Sea water density — the same 1025 kg/m³ calculate_hydrostatics
        // integrates buoyancy with. A second literal of that number would be
        // a drift; read it the way the balance reads it.
        physics.hull_area = mass / (SEAWATER_DENSITY_KG_PER_M3 * waterline);
        physics
    }
}

/// Bug №743: the ship `heading` field, derived from the hull's actual
/// rotation. The arcade mover kept a separate yaw number and rebuilt the
/// quaternion from it every tick; the hydrostatic integrator owns the
/// quaternion (heel and trim are real rotations now), so heading is a
/// PROJECTION of it — the compass direction of the hull's forward axis.
/// `FORWARD` is (0, 0, 1) and the fleet yaw is a turn about +Y, so a
/// `from_euler(h, 0, 0)` hull points forward = (sin h, 0, cos h); the inverse
/// projection is `atan2(forward.x, forward.z)`. With heel and trim present
/// this stays the compass projection of the real forward axis.
pub fn yaw_heading(rotation: Quatf) -> f32 {
    let forward = rotation.mul_vec3(Vec3f::FORWARD);
    forward.x.atan2(forward.z)
}

/// Heave spring of the wave-follow term, N/m.
///
/// Buoyancy itself is the main heave spring (ρ·g·area ≈ 1 MN/m for the
/// frigate), so this only pulls the hull towards the local surface. The
/// historical 10 kN was 1% of buoyancy: the hull barely noticed the wave it
/// floated on.
const WAVE_HEAVE_SPRING: f32 = 200_000.0;
/// Heave damping, N·s/m: ≈0.3 of critical for the frigate's heave
/// (2·sqrt(k·m) ≈ 1.5 MN·s/m), the order real hulls have.
const WAVE_HEAVE_DAMPING: f32 = 400_000.0;
/// Roll/pitch restoring stiffness, N·m/rad: `m·g·GM` with GM ≈ 2 m.
const RESTORING_STIFFNESS: f32 = 10_000_000.0;
/// Roll/pitch damping, N·m·s/rad: a fraction of critical, the way hulls damp.
const RESTORING_DAMPING: f32 = 300_000.0;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShipPhysicsState {
    pub position: Vec3f,
    pub rotation: Quatf,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub thrust: f32,
    pub rudder_angle: f32,
    pub propeller_rpm: f32,
    pub water_level: f32,
    pub submerged_volume: f32,
}

pub struct ShipPhysics {
    config: ShipPhysicsConfig,
    state: ShipPhysicsState,
    forces: Vec3f,
    torques: Vec3f,
    /// Stage III / 6.1: the machinery-derived share of thrust and rudder
    /// authority. Both default to 1 so legacy ships with no station records
    /// behave exactly as before.
    propulsion_factor: f32,
    steering_factor: f32,
    /// Stage III / 6.2: displacement and centre of gravity of water already
    /// inside the hull. Both default to a dry ship; the tick feeds them from
    /// `Ship::flooding_load` every step, so bailing water out lightens the ship
    /// on the very next tick.
    flooding_mass: f32,
    flooding_com: Vec3f,
    /// Stage III / 6.3: the shared ocean surface this hull floats on. `None`
    /// keeps the historical sine-of-X force used by the persisted replay;
    /// a live match installs the authored spec instead.
    ocean: Option<OceanSpec>,
    /// Local sea clock, advanced by `dt` every step. The tick overwrites it
    /// with the authoritative server tick time so ships spawned at different
    /// ticks still sample the same instant.
    ocean_time: f64,
    /// Stage 2 of A12: the f64 accumulator for the hull's position.
    ///
    /// `state.position` is its published f32 view. The tick hands the
    /// published pose back every step, so re-ingesting it would round the
    /// accumulator to f32 each tick and defeat it; it is re-ingested only when
    /// the caller names a pose this hull did not publish (a teleport, a
    /// collision shove).
    authority: rfs_core::world_position::WorldPosition,
}

impl ShipPhysics {
    pub fn new(config: ShipPhysicsConfig) -> Self {
        Self {
            config,
            state: ShipPhysicsState::default(),
            forces: Vec3f::ZERO,
            torques: Vec3f::ZERO,
            propulsion_factor: 1.0,
            steering_factor: 1.0,
            flooding_mass: 0.0,
            flooding_com: Vec3f::ZERO,
            ocean: None,
            ocean_time: 0.0,
            authority: rfs_core::world_position::WorldPosition::ZERO,
        }
    }

    /// Stage III / 6.1: feed the damage system's machinery state into motion.
    /// A non-finite reading is treated as "unknown, not damaged" rather than as
    /// a zero that would invent a dead engine from a bad number.
    pub fn set_mobility(&mut self, propulsion: f32, steering: f32) {
        self.propulsion_factor = if propulsion.is_finite() {
            propulsion.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.steering_factor = if steering.is_finite() {
            steering.clamp(0.0, 1.0)
        } else {
            1.0
        };
    }

    /// Stage III / 6.2: hand the hydrostatics the water the ship is carrying.
    /// A non-finite or negative mass reads as a dry hull rather than as a load
    /// that would make the weight term NaN or reverse its sign.
    pub fn set_flooding_load(&mut self, water_mass: f32, center_of_mass: Vec3f) {
        self.flooding_mass = if water_mass.is_finite() && water_mass > 0.0 {
            water_mass
        } else {
            0.0
        };
        self.flooding_com = if center_of_mass.is_finite() {
            center_of_mass
        } else {
            Vec3f::ZERO
        };
    }

    /// Stage III / 6.3: install the authoritative surface. Sampling happens
    /// at the hull's own XZ, so two ships in the same sea see different
    /// phases — the wave is a place on the ocean, not a property of a ship.
    pub fn set_ocean(&mut self, spec: OceanSpec) {
        self.ocean = Some(spec);
    }

    /// Return to the legacy, replay-frozen sea. Only the golden script and
    /// callers that never installed a spec take this path.
    pub fn clear_ocean(&mut self) {
        self.ocean = None;
    }

    /// Put the sea clock on the server's tick timeline. A bad clock reads as
    /// epoch; the shared sampler wraps it exactly as the shader does.
    pub fn set_ocean_time(&mut self, seconds: f64) {
        self.ocean_time = ocean_time(seconds);
    }

    pub fn ocean_time(&self) -> f64 {
        self.ocean_time
    }

    pub fn set_state(&mut self, state: ShipPhysicsState) {
        // An externally supplied state is authoritative: the accumulator
        // restarts from its (f32) pose rather than fighting it.
        self.authority = rfs_core::world_position::WorldPosition::from_vec3(state.position);
        self.state = state;
    }

    pub fn get_state(&self) -> ShipPhysicsState {
        self.state.clone()
    }

    /// The f64 accumulator behind the published pose.
    ///
    /// Crate-visible, not test-only: the replication path reads it so the wire
    /// carries the authority instead of a value already rounded to f32.
    pub(crate) fn authority(&self) -> rfs_core::world_position::WorldPosition {
        self.authority
    }

    /// Advance one step.
    ///
    /// `throttle` and `rudder_input` are both FACTORS in −1..=1, not angles:
    /// the helm is scaled by this hull's `max_rudder_angle`. A ship record's
    /// `rudder_angle` is bounded by its own `turn_rate` instead (see
    /// `Ship::set_rudder`), so the tick normalizes it before it gets here.
    pub fn update(&mut self, dt: f32, throttle: f32, rudder_input: f32) {
        self.forces = Vec3f::ZERO;
        self.torques = Vec3f::ZERO;

        // A NaN throttle/rudder would ride the clamp into the state and poison
        // every later tick (clamp with NaN bounds keeps the value). Unusable
        // input reads as neutral, like every other guard in this file.
        let throttle = if throttle.is_finite() { throttle } else { 0.0 };
        let rudder_input = if rudder_input.is_finite() {
            rudder_input
        } else {
            0.0
        };
        self.state.thrust = throttle.clamp(-1.0, 1.0);
        let rudder_input = rudder_input.clamp(-1.0, 1.0);
        self.state.rudder_angle = (rudder_input * self.config.max_rudder_angle)
            .clamp(-self.config.max_rudder_angle, self.config.max_rudder_angle);

        // Bug №743: the weight term. Everything in this file is defined
        // against it — buoyancy MEASURES against m*g (hydrostatics name the
        // balance the two reach), yet the weight itself was never applied.
        // Integrated with buoyancy alone, the first tick would have fired the
        // hull UP out of the water at ~10 g. The same finite guard as
        // integrate uses holds here so a broken class config reads as ballast,
        // not as a sign flip.
        // Stage III / 6.2: the water inside the hull is part of the weight the
        // sea has to support. It is NOT a HUD overlay — buoyancy below now has
        // to balance hull plus shipped water, so the hull settles deeper.
        self.forces.y -= 9.81 * self.total_mass();

        self.calculate_hydrostatics();
        self.calculate_propulsion(dt);
        self.calculate_rudder_forces(dt);
        self.calculate_drag(dt);
        self.calculate_wave_forces(dt);

        self.integrate(dt);
        // The sample above was taken at `ocean_time`; only AFTER the step does
        // the clock advance, so dt drives the wave phase without the hull
        // reading one step ahead of the water it was integrated against. The
        // tick re-stamps this from the authoritative clock every step.
        if self.ocean.is_some() {
            self.ocean_time = ocean_time(self.ocean_time + dt as f64);
        }
    }

    /// Bug №743: the mass actually integrated against. One definition for
    /// the gravity term and the integration division — broken numbers (zero,
    /// negative, NaN/non-finite) read as a 1 kg ballast everywhere rather
    /// than dividing into inf/NaN.
    fn effective_mass(config: &ShipPhysicsConfig) -> f32 {
        if config.mass.is_finite() && config.mass > 1e-6 {
            config.mass
        } else {
            1.0
        }
    }

    /// Stage III / 6.2: hull ballast plus the water it has shipped. One method
    /// for the gravity term and the integration division so the two can never
    /// disagree about what a flooded hull weighs.
    fn total_mass(&self) -> f32 {
        Self::effective_mass(&self.config) + self.flooding_mass
    }

    /// Stage III / 6.2: the centre of gravity of hull + shipped water. The
    /// righting arm is measured from THIS point, so water stowed to one side
    /// lists the hull and water stowed high reduces the righting arm.
    fn effective_center_of_mass(&self) -> Vec3f {
        let hull_mass = Self::effective_mass(&self.config);
        let total = hull_mass + self.flooding_mass;
        let center = (self.config.center_of_mass * hull_mass
            + self.flooding_com * self.flooding_mass)
            / total;
        if center.is_finite() {
            center
        } else {
            self.config.center_of_mass
        }
    }

    /// Stage III / 6.2: a high, off-centre water load is beyond the hull's
    /// righting ability. Water mass is part of the condition on purpose: the
    /// dry class has a centre of gravity above its centre of buoyancy too, but
    /// its declared stability model still applies.
    fn is_capsizing(&self) -> bool {
        if self.flooding_mass <= 0.0 {
            return false;
        }
        let com = self.effective_center_of_mass();
        if !com.is_finite() {
            return false;
        }
        com.y > self.config.center_of_buoyancy.y + 3.5 && (com.x.abs() > 0.5 || com.z.abs() > 2.0)
    }

    /// Bug №743: hand the hull's pose over without wiping the parts the
    /// physics owns across ticks (propeller rpm continuity, hydro bookkeeping).
    /// Called at the top of every tick's hydro pass with the ship record's
    /// transform and momenta, so the ship state stays the single source of
    /// truth and the integrator never runs two steps ahead or behind it.
    pub fn set_pose(
        &mut self,
        position: Vec3f,
        rotation: Quatf,
        velocity: Vec3f,
        angular_velocity: Vec3f,
    ) {
        // A12 stage 2: keep the f64 accumulator across the f32 round trip the
        // tick performs every step, and re-ingest only a pose we did not
        // publish ourselves (a teleport, a collision shove, a respawn).
        if position != self.authority.to_vec3() {
            self.authority = rfs_core::world_position::WorldPosition::from_vec3(position);
        }
        self.state.position = position;
        self.state.rotation = rotation;
        self.state.velocity = velocity;
        self.state.angular_velocity = angular_velocity;
    }

    fn calculate_hydrostatics(&mut self) {
        let submerged_depth = (self.config.waterline_height - self.state.position.y).max(0.0);
        // Bug №725: the area is the class's declared one, no longer a shared
        // literal. `max(0.0)` also reads a negative or NaN declaration as "no
        // waterline area" — a broken config must collapse to an unmoving hull,
        // not to a sign-flipped or exploding buoyancy term (the NaN rules of
        // №197/№198 apply here the same way).
        let hull_area = self.config.hull_area.max(0.0);
        self.state.submerged_volume = submerged_depth * hull_area;

        let buoyancy_force = self.state.submerged_volume * SEAWATER_DENSITY_KG_PER_M3 * 9.81;
        self.forces.y += buoyancy_force;

        // Stage III / 6.2: righting is measured from the centre of gravity of
        // the whole loaded ship, not the dry hull's declaration.
        let com_world = self
            .state
            .rotation
            .mul_vec3(self.effective_center_of_mass())
            + self.state.position;
        // The hull's own stability is the wave spring below (`m·g·GM`, the
        // calibrated RESTORING_STIFFNESS), not the raw centre-of-buoyancy
        // gap: for a surface ship the buoyancy line passes through the
        // METACENTRE, which sits above the centre of buoyancy by BM. Treating
        // COB itself as that point gave a negative metacentric height for the
        // default hull (com.y = -2 is above cob.y = -5) and rolled it over in
        // seconds. Hydrostatics therefore contribute only the CHANGE the
        // loaded centre of gravity makes against the dry one, while the dry
        // stability stays with the spring.
        let dry_com_world =
            self.state.rotation.mul_vec3(self.config.center_of_mass) + self.state.position;
        let righting_arm = dry_com_world - com_world;

        let righting_torque = righting_arm.cross(Vec3f::new(0.0, buoyancy_force, 0.0));
        // Stage III / 6.2: with the combined centre of gravity past the
        // metacentre the same lever that used to right the ship now rolls it
        // further over. The sign flip is what makes capsize a physical outcome
        // of the water load rather than a scripted animation.
        if self.is_capsizing() {
            self.torques -= righting_torque;
        } else {
            self.torques += righting_torque;
        }
    }

    fn calculate_propulsion(&mut self, dt: f32) {
        let target_rpm = self.state.thrust * self.config.max_propeller_rpm;
        let rpm_diff = target_rpm - self.state.propeller_rpm;
        self.state.propeller_rpm += rpm_diff * dt * 2.0;

        // Stage III / 6.1: a wounded engine still turns, but it cannot push
        // the hull as hard. The factor comes from the tick's station states.
        let propeller_force = self.state.propeller_rpm
            * self.config.propeller_force_coefficient
            * self.propulsion_factor;
        let forward = self.state.rotation.mul_vec3(Vec3f::FORWARD);
        self.forces += forward * propeller_force;
    }

    fn calculate_rudder_forces(&mut self, _dt: f32) {
        if self.state.velocity.length() < 1.0 {
            return;
        }

        // The rudder acts at the stern, far behind the COG. The old code used
        // center_of_mass.z as the lever — the COG is ~z=0, so the yaw torque
        // was ~0 and the ship could not be steered by the rudder forces.
        // Use a fixed stern lever arm (matches bounds half-length z=150).
        const RUDDER_LEVER_ARM: f32 = -150.0;

        let speed = self.state.velocity.length();
        // Stage III / 6.1: helm damage scales both the lateral force and the
        // yaw torque together, so a destroyed helm cannot steer even while the
        // ship still makes way.
        let rudder_force = self.state.rudder_angle
            * speed
            * speed
            * self.config.rudder_force_coefficient
            * self.steering_factor;
        let right = self.state.rotation.mul_vec3(Vec3f::RIGHT);

        self.forces += right * rudder_force;

        let rudder_torque = RUDDER_LEVER_ARM * rudder_force;
        self.torques.y += rudder_torque;
    }

    fn calculate_drag(&mut self, _dt: f32) {
        let local_vel = self.state.rotation.inverse().mul_vec3(self.state.velocity);
        let speed = local_vel.length();

        // Linear drag needs way through the water; angular drag does not.
        // The early return used to skip the angular term too, so a hull
        // spinning in place (or barely making way) never lost its spin.
        if speed >= 0.1 {
            let drag_force = speed * speed * self.config.drag_coefficient;
            let drag_dir = -local_vel.normalize();
            let world_drag = self.state.rotation.mul_vec3(drag_dir * drag_force);
            self.forces += world_drag;
        }

        let angular_speed = self.state.angular_velocity.length();
        if angular_speed > 0.01 {
            let angular_drag = angular_speed * angular_speed * self.config.angular_drag_coefficient;
            let angular_drag_dir = -self.state.angular_velocity.normalize();
            self.torques += angular_drag_dir * angular_drag;
        }
    }

    fn calculate_wave_forces(&mut self, _dt: f32) {
        let heave_force = match &self.ocean {
            Some(spec) => {
                // Stage III / 6.3: authoritative surface at THIS hull's place
                // and the server's tick time. The damper sees the water's own
                // vertical speed too — a crest rising under a stationary hull
                // pushes it UP, not down. dt is consumed by the clock in
                // `update`, after the sample, so the phase is never read ahead.
                let surface = sample_ocean(
                    spec,
                    self.ocean_time,
                    self.state.position.x as f64,
                    self.state.position.z as f64,
                );
                (surface.height as f32 - self.state.position.y) * WAVE_HEAVE_SPRING
                    + (surface.vertical_velocity as f32 - self.state.velocity.y)
                        * WAVE_HEAVE_DAMPING
            }
            None => {
                // Frozen legacy sea: the position-based sine is what the
                // persisted golden replay was recorded against. Kept only for
                // replay compatibility; a live match installs an OceanSpec.
                let time = self.state.position.x * 0.01;
                let wave_height = (time * self.config.wave_response_frequency).sin()
                    * self.config.wave_response_amplitude;
                (wave_height - self.state.position.y) * WAVE_HEAVE_SPRING
                    - self.state.velocity.y * WAVE_HEAVE_DAMPING
            }
        };
        self.forces.y += heave_force;

        // Bug №195: angular damping stays on its own axes — `angular_velocity`
        // components are real. Stage III / 6.2: capsize is decided in the
        // hydrostatic lever above, not here; a dry hull still gets the normal
        // righting spring, while a high off-centre load reverses that lever.
        let restoring = restoring_torque(
            self.state.rotation,
            self.state.angular_velocity,
            RESTORING_STIFFNESS,
            RESTORING_DAMPING,
        );
        self.torques.x += restoring.x;
        self.torques.y += restoring.y;
        self.torques.z += restoring.z;
    }

    fn integrate(&mut self, dt: f32) {
        // Guards: mass/inertia from config must be positive finite, otherwise
        // /mass -> inf -> NaN spreads over state and network. Bug №743: the
        // mass guard lives in `effective_mass` — the gravity term above must
        // integrated against the SAME ballast, or the two definitions could
        // disagree and resurrect one of the two bugs individually.
        // Stage III / 6.2: a flooded hull accelerates as the loaded mass, not
        // as an empty one — the same total the gravity term above used.
        let mass = self.total_mass();
        let inertia = [
            if self.config.inertia_tensor[0].is_finite() && self.config.inertia_tensor[0] > 1e-6 {
                self.config.inertia_tensor[0]
            } else {
                1.0
            },
            if self.config.inertia_tensor[1].is_finite() && self.config.inertia_tensor[1] > 1e-6 {
                self.config.inertia_tensor[1]
            } else {
                1.0
            },
            if self.config.inertia_tensor[2].is_finite() && self.config.inertia_tensor[2] > 1e-6 {
                self.config.inertia_tensor[2]
            } else {
                1.0
            },
        ];
        let acceleration = self.forces / mass;
        self.state.velocity += acceleration * dt;
        // A12 stage 2: the f64 accumulator takes the step, the f32 field is
        // its published view.
        self.authority = self.authority.plus(self.state.velocity * dt);
        self.state.position = self.authority.to_vec3();

        let angular_acceleration = Vec3f::new(
            self.torques.x / inertia[0],
            self.torques.y / inertia[1],
            self.torques.z / inertia[2],
        );
        self.state.angular_velocity += angular_acceleration * dt;

        let half_omega = Quatf::new(
            self.state.angular_velocity.x * 0.5,
            self.state.angular_velocity.y * 0.5,
            self.state.angular_velocity.z * 0.5,
            0.0,
        );

        let q = self.state.rotation;
        let dq = Quatf::new(
            half_omega.x * q.w + half_omega.y * q.z - half_omega.z * q.y,
            half_omega.y * q.w + half_omega.z * q.x - half_omega.x * q.z,
            half_omega.z * q.w + half_omega.x * q.y - half_omega.y * q.x,
            -half_omega.x * q.x - half_omega.y * q.y - half_omega.z * q.z,
        );

        self.state.rotation = Quatf::new(
            q.x + dq.x * dt,
            q.y + dq.y * dt,
            q.z + dq.z * dt,
            q.w + dq.w * dt,
        )
        .normalize();
    }

    /// Applies an impulse at a world-space point to the hull's physics state.
    ///
    /// Part of the physics library API; the authoritative tick does not call
    /// it - its ram contacts price the loss of way themselves and queue
    /// damage - so this is kept for callers that need the same
    /// velocity/angular-velocity response as the integrator (flooded mass and
    /// inertia included), not as a second tick path.
    pub fn apply_impulse(&mut self, impulse: Vec3f, point: Vec3f) {
        // Bug №159: non-finite impulses or degenerate mass/inertia from bad
        // configs must not divide into inf/NaN that then spreads over the
        // network state. The contact point is part of the same guard: a
        // non-finite point produced a NaN torque (and so a NaN angular
        // velocity) from a perfectly finite impulse.
        if !impulse.is_finite() || !point.is_finite() {
            return;
        }
        // Stage III / 6.2: collisions act on the loaded hull too. A ship with
        // a flooded hold is harder to shove, so ram impulses use total mass.
        let mass = self.total_mass();
        let inertia = [
            if self.config.inertia_tensor[0].is_finite() && self.config.inertia_tensor[0] > 1e-6 {
                self.config.inertia_tensor[0]
            } else {
                1.0
            },
            if self.config.inertia_tensor[1].is_finite() && self.config.inertia_tensor[1] > 1e-6 {
                self.config.inertia_tensor[1]
            } else {
                1.0
            },
            if self.config.inertia_tensor[2].is_finite() && self.config.inertia_tensor[2] > 1e-6 {
                self.config.inertia_tensor[2]
            } else {
                1.0
            },
        ];
        self.state.velocity += impulse / mass;
        let r = point
            - (self
                .state
                .rotation
                .mul_vec3(self.effective_center_of_mass())
                + self.state.position);
        let torque = r.cross(impulse);
        self.state.angular_velocity += Vec3f::new(
            torque.x / inertia[0],
            torque.y / inertia[1],
            torque.z / inertia[2],
        );
    }

    pub fn transform(&self) -> Transform {
        Transform::new(self.state.position, self.state.rotation, Vec3f::ONE)
    }

    pub fn velocity(&self) -> Vec3f {
        self.state.velocity
    }

    pub fn angular_velocity(&self) -> Vec3f {
        self.state.angular_velocity
    }

    pub fn bounds(&self) -> Bounds {
        let half_extents = rfs_ship::ship::hull_world_half_extents(self.state.rotation);
        Bounds::new(
            self.state.position - half_extents,
            self.state.position + half_extents,
        )
    }

    pub fn get_submerged_volume(&self) -> f32 {
        self.state.submerged_volume
    }

    /// Depth of the hull below the waterline, in metres; never negative.
    ///
    /// Part of the physics query API; no tick path reads it today.
    pub fn get_draft(&self) -> f32 {
        (self.config.waterline_height - self.state.position.y).max(0.0)
    }

    // Bug №159: rotation.x/.z are QUATERNION components, not Euler angles.
    // The hull's forward axis is +Z, so heel is the roll about Z and trim is
    // the pitch about X (Bug №1034-adjacent scan finding: these getters used
    // to report rotation about X as heel, which is pitch for this hull).
    pub fn get_heel_angle(&self) -> f32 {
        roll_and_pitch(self.state.rotation).0
    }

    pub fn get_trim_angle(&self) -> f32 {
        roll_and_pitch(self.state.rotation).1
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Wave {
    pub amplitude: f32,
    pub wavelength: f32,
    pub direction: Vec3f,
    pub phase: f32,
    pub speed: f32,
}

pub struct WaveSystem {
    waves: Vec<Wave>,
    time: f32,
}

impl Default for WaveSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl WaveSystem {
    pub fn new() -> Self {
        Self {
            waves: Vec::new(),
            time: 0.0,
        }
    }

    pub fn update(&mut self, dt: f32) {
        self.time += dt;
    }

    pub fn get_height(&self, position: Vec3f) -> f32 {
        let mut height = 0.0;
        for wave in &self.waves {
            if wave.wavelength.is_nan() || wave.wavelength <= 0.0 || !wave.amplitude.is_finite() {
                continue;
            }
            let dot = position.x * wave.direction.x + position.z * wave.direction.z;
            let k = 2.0 * std::f32::consts::PI / wave.wavelength;
            let omega = k * wave.speed;
            height += wave.amplitude * (k * dot - omega * self.time + wave.phase).sin();
        }
        height
    }

    pub fn get_normal(&self, position: Vec3f, epsilon: f32) -> Vec3f {
        let h = self.get_height(position);
        let hx = self.get_height(position + Vec3f::new(epsilon, 0.0, 0.0));
        let hz = self.get_height(position + Vec3f::new(0.0, 0.0, epsilon));

        Vec3f::new(h - hx, epsilon, h - hz).normalize()
    }

    /// Horizontal velocity of the surface at `position` - the time derivative
    /// of [`Self::get_height`].
    ///
    /// Part of the wave query API; the authoritative tick samples the shared
    /// ocean spec instead of a [`WaveSystem`], so nothing in the game calls it
    /// today.
    pub fn get_velocity(&self, position: Vec3f) -> Vec3f {
        let mut vel = Vec3f::ZERO;
        for wave in &self.waves {
            if wave.wavelength.is_nan() || wave.wavelength <= 0.0 || !wave.amplitude.is_finite() {
                continue;
            }
            let dot = position.x * wave.direction.x + position.z * wave.direction.z;
            let k = 2.0 * std::f32::consts::PI / wave.wavelength;
            let omega = k * wave.speed;
            let phase = k * dot - omega * self.time + wave.phase;
            let amplitude = wave.amplitude * omega;
            vel.x += wave.direction.x * amplitude * phase.cos();
            vel.z += wave.direction.z * amplitude * phase.cos();
        }
        vel
    }
}

/// Roll about Z and pitch about X, from a quaternion.
///
/// The hull's long axis is +Z (`Vec3f::FORWARD`), so heel is the rotation
/// about Z and trim is the rotation about X. Bug №195 removed the raw
/// quaternion components; the scan that followed found the recovery still
/// read the X/Y pair, which for this hull is pitch/yaw: heel was damped with
/// no spring while yaw got a spring fighting the rudder.
///
/// The decomposition is `R = Ry(yaw) · Rx(pitch) · Rz(roll)`; the matrix
/// entries it reads are the ones this solver can name unambiguously.
fn roll_and_pitch(rotation: Quatf) -> (f32, f32) {
    let roll = (2.0 * (rotation.x * rotation.y + rotation.w * rotation.z))
        .atan2(1.0 - 2.0 * (rotation.x * rotation.x + rotation.z * rotation.z));
    let pitch = (2.0 * (rotation.w * rotation.x - rotation.y * rotation.z))
        .clamp(-1.0, 1.0)
        .asin();
    (roll, pitch)
}

/// The upright-restoring part of the wave response, as a pure function.
///
/// Split out so it can be checked on its own: inside `calculate_wave_forces` it is
/// added to every other force in the frame, so asserting on the total would test
/// the whole force model instead of this term.
///
/// Spring on the hull's real axes: pitch about X and heel about Z; yaw about Y
/// is damped only, because a spring there would fight the rudder.
fn restoring_torque(
    rotation: Quatf,
    angular_velocity: Vec3f,
    stiffness: f32,
    damping: f32,
) -> Vec3f {
    let (roll, pitch) = roll_and_pitch(rotation);
    Vec3f::new(
        -pitch * stiffness - angular_velocity.x * damping,
        -angular_velocity.y * damping,
        -roll * stiffness - angular_velocity.z * damping,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rfs_core::time::FIXED_DT;

    const STIFFNESS: f32 = 50000.0;
    const DAMPING: f32 = 10000.0;

    fn restoring_for(rotation: Quatf) -> Vec3f {
        restoring_torque(rotation, Vec3f::ZERO, STIFFNESS, DAMPING)
    }

    fn rolled(angle: f32) -> Quatf {
        // The hull's long axis is Z: heel is a roll about it.
        Quatf::from_axis_angle(Vec3f::new(0.0, 0.0, 1.0), angle)
    }

    fn trimmed(angle: f32) -> Quatf {
        // Trim is a pitch about the transverse axis X.
        Quatf::from_axis_angle(Vec3f::new(1.0, 0.0, 0.0), angle)
    }

    /// Bug №195: `rotation.x` and `rotation.z` are quaternion components, not
    /// angles. These assert behaviour rather than axis names, because the old
    /// labels were themselves wrong. The scan after №195 found the recovery
    /// still on the X/Y pair: for a +Z-forward hull that is pitch/yaw, so heel
    /// had no spring and yaw had one. Heel is Z now.
    #[test]
    fn an_upright_ship_gets_no_restoring_torque() {
        let t = restoring_for(Quatf::IDENTITY);
        assert!(
            t.x.abs() < 1e-3 && t.y.abs() < 1e-3 && t.z.abs() < 1e-3,
            "a level ship was given a restoring torque: {:?}",
            t
        );
    }

    /// A hull heeled about z must be pushed back toward level. The sign is the
    /// whole point: a quaternion component's sign is not an angle's sign, so
    /// the old constant pull could drive a capsized hull further over.
    #[test]
    fn a_rolled_ship_is_pushed_back_toward_level() {
        let angle = 0.6_f32;
        let t = restoring_for(rolled(angle));
        assert!(
            t.z < 0.0,
            "a +{angle} rad heel produced {:?}, which does not restore it",
            t
        );
    }

    /// The mirror, so a sign error cannot pass unnoticed.
    #[test]
    fn rolling_the_other_way_torques_the_other_way() {
        let t = restoring_for(rolled(-0.6));
        assert!(
            t.z > 0.0,
            "a negative heel produced {:?}, which does not restore it",
            t
        );
    }

    /// Trim is pitch about x and must restore independently of heel.
    #[test]
    fn a_trimmed_ship_is_pushed_back_toward_level() {
        let t = restoring_for(trimmed(0.4));
        assert!(
            t.x < 0.0,
            "a +0.4 rad trim produced {:?}, which does not restore it",
            t
        );
    }

    /// The defect in one assertion, and the reason a ratio test cannot catch it.
    ///
    /// The old code multiplied a quaternion component by the stiffness, so it
    /// produced `-sin(angle / 2) * stiffness`. A correct spring produces
    /// `-angle * stiffness`. The *ratio* between two different angles is nearly
    /// the same for both (sin(0.1)/sin(0.5) is 0.208, and 0.2/1.0 is 0.200), so
    /// comparing one torque against another proves nothing. Comparing against the
    /// analytic value separates them by a factor of two at 1 rad.
    #[test]
    fn the_restoring_torque_tracks_the_angle_not_the_quaternion_component() {
        for angle in [0.2_f32, 0.6, 1.0, 2.0] {
            let t = restoring_for(rolled(angle)).z;
            let expected = -angle * STIFFNESS;
            let buggy = -(angle / 2.0).sin() * STIFFNESS;

            assert!(
                (t - expected).abs() < 1.0,
                "at {angle} rad expected about {expected}, got {t}"
            );
            assert!(
                (t - buggy).abs() > 1000.0,
                "at {angle} rad the torque {t} still matches the old sin(angle/2) form {buggy}"
            );
        }
    }

    /// Capsized: heeled past 90°. Quaternion component and angle disagree most
    /// here, and the hull must still be pushed back.
    #[test]
    fn a_capsized_hull_is_still_restored() {
        let t = restoring_for(rolled(2.0));
        assert!(
            t.z < 0.0,
            "a capsized hull got no restoring torque: {:?}",
            t
        );
    }

    /// Pitch about x is trim, not heel: the x spring answers it, the z spring
    /// must stay out of it. This is the axis split the scan found reversed.
    #[test]
    fn tilt_about_x_is_trim_not_heel() {
        let t = restoring_for(Quatf::from_axis_angle(Vec3f::new(1.0, 0.0, 0.0), 0.5));
        assert!(t.x < -1.0, "trim got no restoring torque: {:?}", t);
        assert!(
            t.z.abs() < 1e-3,
            "trim was mistaken for a heel torque: {:?}",
            t
        );
    }

    /// Damping must oppose angular velocity, and it is the only term that can
    /// appear with a zero restoring angle.
    #[test]
    fn damping_opposes_angular_velocity() {
        let t = restoring_torque(
            Quatf::IDENTITY,
            Vec3f::new(2.0, -3.0, 4.0),
            STIFFNESS,
            DAMPING,
        );
        assert!(t.x < 0.0, "damping did not oppose +x spin");
        assert!(t.y > 0.0, "damping did not oppose -y spin");
        assert!(t.z < 0.0, "damping did not oppose +z spin");
    }

    /// Regression: the linear-speed early return skipped angular drag too, so
    /// a hull spinning in place never lost its spin. Angular drag does not
    /// need forward way.
    #[test]
    fn angular_drag_still_applies_without_linear_speed() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        physics.set_pose(
            Vec3f::ZERO,
            Quatf::IDENTITY,
            Vec3f::ZERO,
            Vec3f::new(0.0, 5.0, 0.0),
        );
        physics.calculate_drag(FIXED_DT);
        assert!(
            physics.torques.y < 0.0,
            "a spinning hull at rest got no angular drag: {:?}",
            physics.torques
        );
    }

    /// The reported angles must match the angles that were applied, which is
    /// what `get_heel_angle` / `get_trim_angle` already promised (Bug №159).
    #[test]
    fn the_recovered_angles_match_what_was_applied() {
        let q = rolled(0.6);
        let (roll, pitch) = roll_and_pitch(q);
        assert!((roll - 0.6).abs() < 1e-3, "roll recovered as {roll}");
        assert!(pitch.abs() < 1e-3, "a pure roll reported pitch {pitch}");

        let q = trimmed(0.4);
        let (roll, pitch) = roll_and_pitch(q);
        assert!((pitch - 0.4).abs() < 1e-3, "pitch recovered as {pitch}");
        assert!(roll.abs() < 1e-3, "a pure pitch reported roll {roll}");
    }

    /// The getters name the hull's axes too: heel is the roll about Z, trim the
    /// pitch about X. The old recovery read the X/Y pair, so a heeled hull
    /// reported pitch and a trimmed one reported heel.
    #[test]
    fn the_heel_and_trim_getters_follow_the_hull_axes() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        physics.set_pose(Vec3f::ZERO, rolled(0.3), Vec3f::ZERO, Vec3f::ZERO);
        assert!(
            (physics.get_heel_angle() - 0.3).abs() < 1e-3,
            "heel = {}",
            physics.get_heel_angle()
        );
        assert!(
            physics.get_trim_angle().abs() < 1e-3,
            "trim = {}",
            physics.get_trim_angle()
        );

        physics.set_pose(Vec3f::ZERO, trimmed(0.2), Vec3f::ZERO, Vec3f::ZERO);
        assert!(
            (physics.get_trim_angle() - 0.2).abs() < 1e-3,
            "trim = {}",
            physics.get_trim_angle()
        );
        assert!(
            physics.get_heel_angle().abs() < 1e-3,
            "heel = {}",
            physics.get_heel_angle()
        );
    }

    /// The scan's probe: a default hull heeled 0.1 rad completed a full roll
    /// in ~10 s. The angle alone cannot see that: after 2π it reads ~0.1
    /// again, so `|heel| < 0.5` stayed green on a rolled-over hull. The up
    /// vector can tell upright from upside down.
    #[test]
    fn a_heeled_default_hull_is_righted_instead_of_rolling_over() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        physics.set_pose(
            Vec3f::ZERO,
            Quatf::from_axis_angle(Vec3f::FORWARD, 0.1),
            Vec3f::ZERO,
            Vec3f::ZERO,
        );
        for _ in 0..300 {
            physics.update(FIXED_DT, 0.0, 0.0);
        }
        let up = physics.transform().rotation.mul_vec3(Vec3f::UP);
        let heel = physics.get_heel_angle();
        assert!(
            up.y > 0.9,
            "a 0.1 rad heel rolled the hull over: up = {up:?}, heel reads {heel}"
        );
    }

    /// Scan finding: a NaN throttle/rudder rode the clamp into the state and
    /// poisoned every later tick.
    #[test]
    fn a_non_finite_throttle_or_rudder_does_not_poison_the_state() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        physics.update(FIXED_DT, f32::NAN, f32::NAN);
        let state = physics.get_state();
        assert!(state.thrust.is_finite(), "thrust = {}", state.thrust);
        assert!(
            state.rudder_angle.is_finite(),
            "rudder = {}",
            state.rudder_angle
        );
        assert!(physics.velocity().is_finite());
        assert!(physics.angular_velocity().is_finite());
    }

    /// Bug №725: a class file predating the field must load through the
    /// explicit default and not through f32's derived `0.0`, which is "no
    /// buoyancy at all". The value is the calibrated `DEFAULT_HULL_AREA`
    /// (100 m²: a 500 t hull at a 5 m waterline), not the historical 1000.
    #[test]
    fn a_class_file_without_hull_area_loads_the_hardcoded_default() {
        let mut value = serde_json::to_value(ShipPhysicsConfig::default())
            .expect("the default config serializes");
        let obj = value
            .as_object_mut()
            .expect("the config serializes as an object");
        let removed = obj.remove("hull_area");
        assert_eq!(
            removed,
            Some(serde_json::json!(100.0)),
            "the default is the calibrated waterline area"
        );
        // Vec3f does not have a Default-derived wire form at issue here; the
        // full object minus the one key is exactly an old class file's entry.
        let config: ShipPhysicsConfig =
            serde_json::from_value(value).expect("a class file without the field loads");
        assert_eq!(config.hull_area, DEFAULT_HULL_AREA);
    }

    /// Bug №725: a declared area is taken, so a second class can differ from
    /// the first without touching physics.rs.
    #[test]
    fn a_declared_hull_area_is_taken_over_the_default() {
        let mut value = serde_json::to_value(ShipPhysicsConfig::default())
            .expect("the default config serializes");
        value
            .as_object_mut()
            .expect("an object")
            .insert("hull_area".to_string(), serde_json::json!(2300.0));
        let config: ShipPhysicsConfig = serde_json::from_value(value).expect("the override loads");
        assert_eq!(config.hull_area, 2300.0);
    }

    /// Bug №725: the hydrostatics integrate over the class's declared area,
    /// not over the old hardcoded `1000.0` — this test is the one that would
    /// go red if the literal moved back into `calculate_hydrostatics`.
    /// Scan finding: the hull box did not turn with the pose, so a beam-on
    /// hull still had its 300 m side along Z.
    #[test]
    fn the_physics_hull_bounds_turn_with_the_pose() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        physics.set_pose(
            Vec3f::ZERO,
            Quatf::from_axis_angle(Vec3f::UP, std::f32::consts::FRAC_PI_2),
            Vec3f::ZERO,
            Vec3f::ZERO,
        );
        let bounds = physics.bounds();
        let width = bounds.max - bounds.min;
        assert!(
            (width.x - 300.0).abs() < 1e-2,
            "the long side did not turn onto X: {width:?}"
        );
        assert!(
            (width.z - 100.0).abs() < 1e-2,
            "the beam did not turn onto Z: {width:?}"
        );
    }

    #[test]
    fn hydrostatics_uses_the_declared_hull_area() {
        let config = ShipPhysicsConfig {
            hull_area: 2000.0,
            ..ShipPhysicsConfig::default()
        };
        let mut physics = ShipPhysics::new(config);
        // The default state floats at y=0, the default waterline is 5 m:
        // 5 m of draft over a 2000 m² waterline area.
        physics.update(FIXED_DT, 0.0, 0.0);
        assert_eq!(
            physics.get_submerged_volume(),
            10000.0,
            "5 m draft over a 2000 m² waterline"
        );

        for broken in [0.0, -300.0, f32::NAN] {
            let config = ShipPhysicsConfig {
                hull_area: broken,
                ..ShipPhysicsConfig::default()
            };
            let mut physics = ShipPhysics::new(config);
            physics.update(FIXED_DT, 0.0, 0.0);
            assert_eq!(
                physics.get_submerged_volume(),
                0.0,
                "a {broken} declaration must read as no waterline area"
            );
        }
    }

    /// Bug №743: the bridge from a ship class to its physics config — the
    /// four JSON numbers travel, the engine/wave numbers stay default, and
    /// the hull area is the EQUILIBRIUM area `m/(ρ·waterline)`, so the fleet
    /// pose is where the hull rests, not where it launches from.
    #[test]
    fn a_ship_class_maps_into_the_physics_config() {
        let class = rfs_ship::ship::ShipConfig {
            mass: 800_000.0,
            waterline_height: 6.0,
            center_of_mass: rfs_core::math::Vec3f::new(0.0, -3.0, 0.0),
            center_of_buoyancy: rfs_core::math::Vec3f::new(0.0, -6.0, 0.0),
            ..Default::default()
        };

        let physics = ShipPhysicsConfig::from_ship_config(&class);
        assert_eq!(physics.mass, 800_000.0, "the class mass travels");
        assert_eq!(physics.waterline_height, 6.0, "the class waterline travels");
        assert_eq!(
            physics.center_of_mass.y, -3.0,
            "the class center of mass travels"
        );
        assert_eq!(physics.center_of_buoyancy.y, -6.0);
        assert_eq!(
            physics.drag_coefficient,
            ShipPhysicsConfig::default().drag_coefficient,
            "no class section for engine numbers yet: defaults carry"
        );
        // m = draft·area·ρ exactly → the declared waterline depth is the
        // equilibrium draft.
        let expected_area = 800_000.0 / (SEAWATER_DENSITY_KG_PER_M3 * 6.0);
        assert!(
            (physics.hull_area - expected_area).abs() < 1e-2,
            "the equilibrium area m/(ρ·waterline), got {} expected {expected_area}",
            physics.hull_area
        );
    }

    /// Bug №743: broke numbers in the class JSON never turn into a physics
    /// config that divides by zero or floats a sign — they read as the
    /// default ballast, the same policy the integrator's guards hold.
    #[test]
    fn a_broken_ship_class_reads_as_the_default_ballast() {
        let class = rfs_ship::ship::ShipConfig {
            mass: f32::NAN,
            waterline_height: -2.0,
            center_of_mass: rfs_core::math::Vec3f::new(0.0, f32::NAN, 0.0),
            ..Default::default()
        };

        let physics = ShipPhysicsConfig::from_ship_config(&class);
        assert_eq!(
            physics.mass,
            ShipPhysicsConfig::default().mass,
            "NaN mass reads as the default, never as a sign flip"
        );
        assert_eq!(
            physics.waterline_height,
            ShipPhysicsConfig::default().waterline_height,
            "a negative waterline reads as the default"
        );
        assert_eq!(
            physics.center_of_mass,
            ShipPhysicsConfig::default().center_of_mass,
            "a NaN center of mass reads as the default"
        );
        assert!(physics.hull_area.is_finite() && physics.hull_area > 0.0);
    }

    /// Bug №743: heading is the compass projection of the real rotation —
    /// round-trips the arcade's own `from_euler(heading, 0, 0)` convention
    /// so the fleet's numbering of bearings does not shift under the cutover.
    #[test]
    fn yaw_heading_round_trips_the_fleet_convention() {
        // Angle comparison on the circle: the flat difference is wrong exactly
        // at the ±PI seam, where float rounding of `from_euler(PI, ..)` can
        // tilt the nose a hair past the seam and the projection reports
        // -PI+eps. That is the same bearing, not a different one.
        let wrap = |angle: f32| {
            angle - 2.0 * core::f32::consts::PI * (angle / (2.0 * core::f32::consts::PI)).round()
        };
        for heading in [
            0.0,
            0.25,
            -0.25,
            core::f32::consts::FRAC_PI_2,
            core::f32::consts::PI,
        ] {
            let rotation = Quatf::from_euler(heading, 0.0, 0.0);
            let back = yaw_heading(rotation);
            assert!(
                wrap(back - heading).abs() < 1e-4,
                "heading {heading} recovered as {back}"
            );
        }
        // A heeled/trimmed hull still faces the way its nose points.
        let heeled = Quatf::from_euler(core::f32::consts::FRAC_PI_2, 0.0, 0.0)
            .mul_vec3(rfs_core::math::Vec3f::FORWARD);
        assert!(
            (heeled.x - 1.0).abs() < 1e-4,
            "a half-right turn points the nose at +X, got {heeled:?}"
        );
    }

    /// Bug №743: the weight term against buoyancy. An idle hull integrated
    /// from the fleet pose must come to rest around it — without gravity the
    /// buoyancy alone had a hull rocketing UP at ~10 g on the first tick.
    /// The config goes through the class bridge (`from_ship_config`), the
    /// same path every real ship takes at spawn: that is the path whose
    /// equilibrium IS the fleet pose. The naked default config keeps the
    /// historical №725 numbers and is NOT balanced deliberately.
    #[test]
    fn an_idle_hull_rests_at_the_fleet_pose_not_in_the_sky() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let mut physics = ShipPhysics::new(config);
        let dt = FIXED_DT;
        for _ in 0..120 {
            physics.update(dt, 0.0, 0.0);
        }
        let state = physics.get_state();
        assert!(
            state.position.y.abs() < 2.0,
            "an idle, non-flooded hull must rest near y=0, drifted to {}",
            state.position.y
        );
        assert!(
            state.velocity.y.abs() < 5.0,
            "the heave motion must be bounded, velocity.y = {}",
            state.velocity.y
        );
    }

    /// Stage III / 6.1: a damaged engine is not just a red light on the HUD.
    /// The integrator must build less way from the same throttle.
    /// A12 stage 2: the tick hands the published f32 pose back every step; the
    /// accumulator must keep its f64 fraction instead of restarting from the
    /// rounded value.
    #[test]
    fn the_hull_keeps_its_f64_fraction_across_the_published_round_trip() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        let velocity = Vec3f::new(0.01, 0.0, 0.0);
        physics.set_pose(Vec3f::ZERO, Quatf::IDENTITY, velocity, Vec3f::ZERO);
        physics.update(FIXED_DT, 0.0, 0.0);
        let first = physics.authority();
        assert!(first.x > 0.0, "the hull did not move");

        // The round trip the tick performs: hand back exactly what was published.
        let published = physics.get_state().position;
        physics.set_pose(published, Quatf::IDENTITY, velocity, Vec3f::ZERO);
        physics.update(FIXED_DT, 0.0, 0.0);
        let second = physics.authority();

        let step = f64::from(velocity.x) * f64::from(FIXED_DT);
        assert!(
            (second.x - (first.x + step)).abs() < 1e-6,
            "the accumulator restarted from the rounded pose: {} vs {}",
            second.x,
            first.x + step
        );

        // A teleport is authoritative and re-ingests exactly.
        let teleport = Vec3f::new(5.0, 0.0, 0.0);
        physics.set_pose(teleport, Quatf::IDENTITY, Vec3f::ZERO, Vec3f::ZERO);
        assert_eq!(
            physics.authority(),
            rfs_core::world_position::WorldPosition::from_vec3(teleport)
        );
    }

    #[test]
    fn a_damaged_engine_builds_less_speed() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let run = |propulsion: f32| {
            let mut physics = ShipPhysics::new(config.clone());
            physics.set_mobility(propulsion, 1.0);
            for _ in 0..60 {
                physics.update(FIXED_DT, 1.0, 0.0);
            }
            physics.get_state().velocity.length()
        };

        let intact = run(1.0);
        let damaged = run(0.5);
        // Calibrated: 0.5 m/s² over 2 s is ≈1 m/s before drag, so "built
        // way" is well below the old arcade threshold of 1.0.
        assert!(intact > 0.5, "the intact hull never built way: {intact}");
        assert!(
            damaged < intact * 0.75,
            "half a propulsion plant still made full speed: {damaged} vs {intact}"
        );
    }

    /// Stage III / 6.1: a destroyed helm must not answer the rudder. The
    /// speed gate in `calculate_rudder_forces` needs a moving hull, so the
    /// fixture is launched with real forward velocity.
    #[test]
    fn a_destroyed_helm_ignores_the_rudder() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let run = |steering: f32| {
            let mut physics = ShipPhysics::new(config.clone());
            physics.set_pose(
                Vec3f::ZERO,
                Quatf::IDENTITY,
                Vec3f::new(0.0, 0.0, 20.0),
                Vec3f::ZERO,
            );
            physics.set_mobility(1.0, steering);
            for _ in 0..30 {
                physics.update(FIXED_DT, 0.0, 1.0);
            }
            physics.get_state().angular_velocity.length()
        };

        let intact = run(1.0);
        let destroyed = run(0.0);
        assert!(
            intact > 1e-3,
            "the intact rudder never turned the hull: {intact}"
        );
        assert_eq!(
            destroyed, 0.0,
            "a destroyed helm still steered: {destroyed}"
        );
    }

    /// Stage III / 6.2: water inside the hull is displacement. The same hull
    /// carrying 100 t of it must settle deeper than a dry one — draft is not a
    /// decorative number, it is the balance between weight and buoyancy.
    #[test]
    fn shipped_water_deepens_the_draft() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let settle_height = |water_mass: f32| {
            let mut physics = ShipPhysics::new(config.clone());
            if water_mass > 0.0 {
                physics.set_flooding_load(water_mass, Vec3f::new(0.0, -2.0, 0.0));
            }
            for _ in 0..600 {
                physics.update(FIXED_DT, 0.0, 0.0);
            }
            let mut summed = 0.0;
            for _ in 0..120 {
                physics.update(FIXED_DT, 0.0, 0.0);
                summed += physics.get_state().position.y;
            }
            summed / 120.0
        };

        let dry = settle_height(0.0);
        let flooded = settle_height(100_000.0);
        assert!(
            flooded < dry - 0.5,
            "100 t of shipped water did not sink the hull: {flooded} vs {dry}"
        );
    }

    /// Stage III / 6.2: water stowed to one side moves the centre of gravity
    /// off the centreline, and the righting arm measured from it lists the
    /// hull. The dry hull has no such arm and stays upright.
    #[test]
    fn off_center_water_lists_the_hull() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let list_rate = |center: Option<Vec3f>| {
            let mut physics = ShipPhysics::new(config.clone());
            if let Some(center) = center {
                physics.set_flooding_load(100_000.0, center);
            }
            for _ in 0..30 {
                physics.update(FIXED_DT, 0.0, 0.0);
            }
            physics.get_state().angular_velocity.z.abs()
        };

        let dry = list_rate(None);
        let listed = list_rate(Some(Vec3f::new(8.0, -1.0, 0.0)));
        assert!(dry < 1e-3, "a dry hull listed by itself: {dry}");
        // Calibrated roll inertia (hull-scale) makes the initial list rate
        // tens of times smaller than with the historical toy inertia; the
        // point of the test is that it is a real rate, not that it is fast.
        assert!(
            listed > 0.02,
            "off-centre water did not create a list: {listed}"
        );
    }

    /// Stage III / 6.2: where the water sits vertically matters too. Water
    /// high in the hull raises the centre of gravity and reverses the righting
    /// response; the same water in a low hold still rights the heel.
    ///
    /// The assertion is the SIGN of the first tick's heel rate, not its
    /// magnitude: with the stability owned by the metacentric spring, a high
    /// load has a small positive feedback while a low one is pushed back
    /// hard, so comparing |rate| would call the stronger righting "less
    /// stable". The sign is the physical statement.
    #[test]
    fn water_stowed_high_costs_stability() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let first_tick_roll_rate = |center: Vec3f| {
            let mut physics = ShipPhysics::new(config.clone());
            physics.set_flooding_load(100_000.0, center);
            physics.set_pose(
                Vec3f::ZERO,
                Quatf::from_axis_angle(Vec3f::FORWARD, 0.1),
                Vec3f::ZERO,
                Vec3f::ZERO,
            );
            physics.update(FIXED_DT, 0.0, 0.0);
            physics.get_state().angular_velocity.z
        };

        let low = first_tick_roll_rate(Vec3f::new(0.0, -4.0, 0.0));
        let high = first_tick_roll_rate(Vec3f::new(0.0, 4.0, 0.0));
        assert!(low.is_finite() && high.is_finite());
        assert!(
            low < 0.0,
            "water in a low hold did not right the heel: {low}"
        );
        assert!(
            high > low,
            "water stowed high did not weaken the righting: high {high}, low {low}"
        );
        assert!(
            high < 0.0,
            "100 t at y=4 is not yet past the metacentre; it must still right: {high}"
        );
    }

    /// Stage III / 6.2: a high, off-centre water load puts the combined
    /// centre of gravity past the metacentre. The hydrostatics use exactly
    /// this predicate to reverse the righting lever; a dry hull or a low hold
    /// must never enter that branch.
    #[test]
    fn high_off_center_water_is_beyond_righting() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let dry = ShipPhysics::new(config.clone());
        assert!(!dry.is_capsizing(), "a dry hull was marked as capsizing");

        let mut low = ShipPhysics::new(config.clone());
        low.set_flooding_load(100_000.0, Vec3f::new(8.0, -1.0, 0.0));
        assert!(
            !low.is_capsizing(),
            "water in a low hold should only list the ship"
        );

        let mut high = ShipPhysics::new(config);
        high.set_flooding_load(100_000.0, Vec3f::new(8.0, 4.0, 0.0));
        assert!(
            high.is_capsizing(),
            "high off-centre water was still treated as rightable"
        );
    }

    /// Stage III / 6.2: the predicate is not decoration — the first tick after
    /// a roll must push a rightable hull back and a capsizing hull further
    /// over. Opposite signs are the negative control for the lever's sign.
    #[test]
    fn a_capsizing_load_reverses_the_righting_lever() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let first_tick_roll_rate = |center: Vec3f| {
            let mut physics = ShipPhysics::new(config.clone());
            physics.set_flooding_load(100_000.0, center);
            physics.set_pose(
                Vec3f::ZERO,
                Quatf::from_axis_angle(Vec3f::FORWARD, 0.1),
                Vec3f::ZERO,
                Vec3f::ZERO,
            );
            physics.update(FIXED_DT, 0.0, 0.0);
            physics.get_state().angular_velocity.z
        };

        let righted = first_tick_roll_rate(Vec3f::new(8.0, -1.0, 0.0));
        let capsizing = first_tick_roll_rate(Vec3f::new(8.0, 4.0, 0.0));
        assert!(
            righted < 0.0,
            "a low hold did not right the roll: {righted}"
        );
        assert!(
            capsizing > 0.0,
            "a capsizing load still righted the roll: {capsizing}"
        );
    }

    /// Stage III / 6.3: with a shared spec installed, a hull sitting at the
    /// origin still feels the sea. The frozen legacy sine reads exactly zero
    /// there, which is the negative control for this test.
    #[test]
    fn the_shared_surface_lifts_a_stationary_hull() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let spec = OceanSpec::default();
        let surface = sample_ocean(&spec, 1.0, 0.0, 0.0);
        assert!(surface.height > 0.0 && surface.vertical_velocity > 0.0);

        let mut physics = ShipPhysics::new(config);
        physics.set_ocean(spec);
        physics.set_ocean_time(1.0);
        physics.set_pose(Vec3f::ZERO, Quatf::IDENTITY, Vec3f::ZERO, Vec3f::ZERO);
        physics.update(FIXED_DT, 0.0, 0.0);
        let vy = physics.get_state().velocity.y;
        assert!(
            vy > 0.0,
            "a rising surface under a still hull produced no lift: {vy}"
        );
    }

    /// Stage III / 6.3: the wave clock is time, not X. Two identical hulls
    /// sampled at different ticks must see different water; a flat spec must
    /// leave both alone.
    #[test]
    fn the_ocean_clock_is_time_not_ship_position() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let vy_at = |time: f64| {
            let mut physics = ShipPhysics::new(config.clone());
            physics.set_ocean(OceanSpec::default());
            physics.set_ocean_time(time);
            physics.set_pose(Vec3f::ZERO, Quatf::IDENTITY, Vec3f::ZERO, Vec3f::ZERO);
            physics.update(FIXED_DT, 0.0, 0.0);
            physics.get_state().velocity.y
        };
        let first = vy_at(1.0);
        let second = vy_at(2.0);
        assert!(
            (first - second).abs() > 1e-4,
            "changing only the clock did not change the wave: {first} vs {second}"
        );

        let mut calm = ShipPhysics::new(config);
        calm.set_ocean(OceanSpec::calm());
        calm.set_ocean_time(1.0);
        calm.set_pose(Vec3f::ZERO, Quatf::IDENTITY, Vec3f::ZERO, Vec3f::ZERO);
        for _ in 0..10 {
            calm.update(FIXED_DT, 0.0, 0.0);
        }
        assert!(
            calm.get_state().velocity.y.abs() < 1e-5,
            "a glassy sea moved the hull: {}",
            calm.get_state().velocity.y
        );
    }

    /// Stage III / 6.3: dt advances the phase after the sample, and an
    /// authoritative tick stamp wins over the locally accumulated clock.
    #[test]
    fn the_sea_clock_advances_with_dt_and_accepts_a_tick_stamp() {
        let config = ShipPhysicsConfig::from_ship_config(&rfs_ship::ship::ShipConfig::default());
        let mut physics = ShipPhysics::new(config);
        physics.set_ocean(OceanSpec::default());
        physics.set_ocean_time(5.0);
        physics.update(FIXED_DT, 0.0, 0.0);
        assert!((physics.ocean_time() - (5.0 + FIXED_DT as f64)).abs() < 1e-9);
        physics.set_ocean_time(10.0);
        assert_eq!(physics.ocean_time(), 10.0);
        physics.set_ocean_time(f64::NAN);
        assert_eq!(physics.ocean_time(), 0.0);
    }

    /// Bug №882 (API contract): `apply_impulse` guarded the impulse but not
    /// the contact point, so a finite impulse at a non-finite point produced a
    /// NaN torque and a NaN angular velocity that would spread over the
    /// network state.
    #[test]
    fn a_non_finite_impulse_point_cannot_poison_the_state() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        let before = physics.get_state();
        physics.apply_impulse(Vec3f::new(1000.0, 0.0, 0.0), Vec3f::new(f32::NAN, 0.0, 0.0));
        let after = physics.get_state();
        assert_eq!(
            after.velocity.x, before.velocity.x,
            "a bad contact point still moved the hull"
        );
        assert!(
            after.angular_velocity.is_finite(),
            "a bad contact point poisoned the angular velocity: {:?}",
            after.angular_velocity
        );
    }

    /// The guard must not swallow a good call: an off-centre impulse changes
    /// both linear and angular velocity.
    #[test]
    fn a_finite_off_center_impulse_moves_and_turns_the_hull() {
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
        physics.apply_impulse(
            Vec3f::new(1_000_000.0, 0.0, 0.0),
            Vec3f::new(0.0, -2.0, 10.0),
        );
        assert!(physics.velocity().x > 0.0);
        assert!(physics.angular_velocity().is_finite());
        assert!(
            physics.angular_velocity().y.abs() > 0.0,
            "an off-centre impulse produced no torque"
        );
    }
}
