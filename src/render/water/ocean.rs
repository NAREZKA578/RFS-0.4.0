//! A CPU Gerstner ocean, plus the GPU mesh that draws it.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The full `WaterPass` needs a reflection image, a refraction image and the
//! opaque pass's depth, and refuses to shade a surface it cannot shade
//! honestly. This module is the simulation-first slice that does not need any
//! of them: a dense grid displaced on the CPU by the same [`WaveSystem`] that
//! answers the ship's buoyancy queries, uploaded into a vertex buffer and drawn
//! by the existing geometry pass.
//!
//! The two halves are deliberately one object. If the drawn vertices came from
//! one wave field and the ship floated on another, the hull would sink through
//! crests that are visibly somewhere else — the kind of mismatch that looks
//! like a physics bug and is really a second source of truth.
//!
//! What this is not: reflective water. There is no mirror camera, no Fresnel
//! reflection and no refraction. The surface is opaque and lit by the geometry
//! pass's single directional light, with vertex colours marking deep water and
//! crests. That keeps the slice honest and leaves `WaterPass` for the frame
//! that can supply its inputs.

use std::sync::Arc;
use std::time::Duration;

use glam::{Vec2, Vec3, Vec4};
use rfs_core::ocean::OceanSpec;
use rfs_core::weather::WeatherState;

use crate::render::meshes::mesh::{Mesh, Vertex};
use crate::render::scene::culling::Aabb;
use crate::render::water::waves::WaveSystem;
use crate::rhi::{Buffer, BufferUsage, Device, RhiResult};

/// Side length of the ocean plane, in world units.
pub const OCEAN_SIZE: f32 = 600.0;
/// Grid cells per side. 224 gives 50 625 vertices and a 2.68 m cell, which
/// resolves the 24 m wave with nine samples per wavelength. The per-frame CPU
/// rebuild still fits in a few milliseconds; the 160-cell grid left the short
/// swell looking like a corrugated plate.
pub const OCEAN_SEGMENTS: u32 = 224;
/// The world-space height the undistorted sea sits at.
pub const OCEAN_LEVEL: f32 = -0.9;

/// Trough colour. Linear-ish values because the geometry shader multiplies
/// them by the light without a gamma conversion in between. The water shader
/// takes its palette from `WaterMaterial::ocean`; these remain the fallback
/// used when the water pipeline is not installed. Kept in step with the
/// material preset so both paths draw the same sea.
pub const OCEAN_DEEP_COLOR: Vec4 = Vec4::new(0.005, 0.034, 0.086, 1.0);
/// Crest colour, mixed in by the wave height at each vertex.
pub const OCEAN_CREST_COLOR: Vec4 = Vec4::new(0.016, 0.118, 0.166, 1.0);

/// The wave field and the sampling used by both the mesh and the ship.
pub struct Ocean {
    size: f32,
    segments: u32,
    level: f32,
    waves: WaveSystem,
    /// Where the drawn patch is centred, in world XZ. The wave field itself
    /// is defined everywhere; only the finite grid moves. A connected client
    /// walks a server world measured in kilometres, and the grid (600 m wide)
    /// must follow the camera or the sea ends in black space a hundred
    /// metres from the hull. Default: centred on the origin, exactly what the
    /// menu scene always did.
    center: Vec2,
}

impl Ocean {
    /// Build a sea of `size` x `size` world units, `segments` cells per side,
    /// whose calm surface is at `level`.
    pub fn new(size: f32, segments: u32, level: f32) -> Self {
        Self::from_spec(&OceanSpec::default(), size, segments, level)
    }

    /// Build a drawn sea from the server's authored spectrum. The mesh and the
    /// ship's buoyancy queries then read the same four waves the integrator
    /// uses, instead of a separate client-only wave table.
    pub fn from_spec(spec: &OceanSpec, size: f32, segments: u32, level: f32) -> Self {
        let waves = WaveSystem::from_spec(spec);
        Self {
            size: size.max(1.0),
            segments: segments.max(1),
            level,
            waves,
            center: Vec2::ZERO,
        }
    }

    pub fn size(&self) -> f32 {
        self.size
    }

    pub fn segments(&self) -> u32 {
        self.segments
    }

    /// The height the calm surface would have.
    pub fn level(&self) -> f32 {
        self.level
    }

    /// Where the drawn patch is centred, in world XZ.
    pub fn center(&self) -> Vec2 {
        self.center
    }

    /// Move the drawn patch to a new world XZ centre.
    ///
    /// The wave phase is sampled at each vertex's *world* position, so a
    /// moved patch still shows the same sea: the pattern is anchored to the
    /// world, only the finite window over it slides. Callers that hand-craft
    /// a centre should snap it to whole grid cells (`size / segments`), which
    /// keeps every vertex at a world position it already had — a recentred
    /// patch is then pixel-identical to the old one and nothing swims.
    pub fn set_center(&mut self, center: Vec2) {
        self.center = center;
    }

    /// Half the patch's side length: the farthest the surface reaches from
    /// its centre.
    pub fn half_extent(&self) -> f32 {
        self.size * 0.5
    }

    /// Slide the drawn patch toward `focus` (a world XZ point, e.g. the
    /// camera's or our hull's position), so a connected client walking a
    /// kilometre-scale server world keeps the sea under it instead of
    /// leaving it behind.
    ///
    /// The move happens only once the focus has drifted past a quarter of
    /// the patch's side (the sea's edge would be closing in otherwise), and
    /// the new centre is snapped to whole grid cells: the new window then
    /// covers exactly vertex positions the old one did, so the drawn sea is
    /// identical — only moved, never swimming. Returns whether it moved.
    pub fn recenter_toward(&mut self, focus: Vec3) -> bool {
        let threshold = self.size * 0.25;
        let offset = Vec2::new(focus.x, focus.z) - self.center;
        if offset.length() <= threshold {
            return false;
        }
        let cell = self.size / self.segments as f32;
        self.center = Vec2::new(
            (focus.x / cell).round() * cell,
            (focus.z / cell).round() * cell,
        );
        true
    }

    pub fn waves(&self) -> &WaveSystem {
        &self.waves
    }

    pub fn waves_mut(&mut self) -> &mut WaveSystem {
        &mut self.waves
    }

    /// Stage III / 6.4: install the match weather on the drawn surface. The
    /// authored spectrum is kept; the visible waves are re-derived from it.
    pub fn set_weather(&mut self, weather: Option<WeatherState>) {
        self.waves.set_weather(weather);
    }

    pub fn weather(&self) -> Option<WeatherState> {
        self.waves.weather()
    }

    pub fn update(&mut self, delta_time: Duration) {
        self.waves.update(delta_time);
    }

    /// Stamp the surface from an external clock without advancing it a second
    /// time. A connected client calls this with the server's simulation time
    /// before asking the mesh to rebuild.
    pub fn set_time(&mut self, seconds: f64) {
        self.waves.set_time(seconds);
    }

    /// Advance the shared surface from the frame dt, or put it on the server's
    /// clock. There is one clock source per frame, never two added together.
    pub fn advance_or_stamp(&mut self, delta_time: Duration, server_time: Option<f64>) {
        self.waves.advance_or_stamp(delta_time, server_time);
    }

    /// World-space surface height at `(x, z)`, including [`Self::level`].
    ///
    /// Sampled at the world position itself, with no inversion of the Gerstner
    /// horizontal displacement. The server's authoritative
    /// `rfs_core::ocean::sample` is a pure height field: it never moves the
    /// query sideways. Inverting here made the client answer for the water
    /// that *used to be* at `(x, z)`, which differs by metres from what the
    /// server integrates the hull against. The drawn mesh still shows the
    /// displaced Gerstner surface; buoyancy and every other query now agree
    /// with the authority.
    pub fn height_at(&self, x: f32, z: f32) -> f32 {
        self.level + self.waves.get_height(Vec3::new(x, 0.0, z))
    }

    /// World-space surface normal at `(x, z)`, pointing up.
    ///
    /// Finite difference of [`Self::height_at`], so the normal describes the
    /// same height field the server uses rather than the displaced visual
    /// surface's tangent frame.
    pub fn normal_at(&self, x: f32, z: f32) -> Vec3 {
        let epsilon = 0.1;
        let height = self.height_at(x, z);
        let dx = (self.height_at(x + epsilon, z) - height) / epsilon;
        let dz = (self.height_at(x, z + epsilon) - height) / epsilon;
        let normal = Vec3::new(-dx, 1.0, -dz);
        if normal.length_squared() < 1e-12 || !normal.is_finite() {
            Vec3::Y
        } else {
            normal.normalize()
        }
    }

    /// Vertices and triangle indices for the current sea.
    ///
    /// Vertex positions are already in world space (including the level), so
    /// the water entity's transform stays identity and the buoyancy query and
    /// the drawn surface share one coordinate space.
    pub fn build_geometry(&self) -> (Vec<Vertex>, Vec<u32>) {
        let stride = self.segments as usize + 1;
        let mut vertices = vec![Vertex::default(); stride * stride];
        self.fill_vertices(&mut vertices);

        let mut indices = Vec::with_capacity(self.segments as usize * self.segments as usize * 6);
        // The vertices are laid out with `segments + 1` per row, so the index
        // of the next row is `a + stride`, not `a + segments`. Using the cell
        // count as the row stride (the obvious mistake) shifts every row by
        // one vertex per row and stitches triangles across non-adjacent rows:
        // the surface still covers the screen, but it is made of large skewed
        // plates rather than the grid the vertices describe.
        let stride = self.segments + 1;
        for row in 0..self.segments {
            for col in 0..self.segments {
                let a = row * stride + col;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                // Counter-clockwise seen from above. The geometry pass is
                // double-sided, but a correct winding keeps the normals and
                // any future back-face culling in agreement.
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }

        (vertices, indices)
    }

    /// Recompute `vertices` for the current time and wave scale.
    ///
    /// The length is fixed by the grid, so this reuses the caller's allocation
    /// rather than building a fresh vector every frame. Returns the axis-aligned
    /// bounding box of the generated vertices so callers can keep mesh bounds in
    /// sync without a second pass over the vertex array.
    pub fn fill_vertices(&self, vertices: &mut [Vertex]) -> Aabb {
        let stride = self.segments as usize + 1;
        debug_assert_eq!(
            vertices.len(),
            stride * stride,
            "the ocean vertex buffer must match the grid"
        );

        // Bug #807: the rows of the grid are independent, and the per-vertex
        // work is four waves' trigonometry. Spreading the rows over the
        // machine's cores is the part of the per-frame rebuild that can be
        // removed without changing the picture or the vertex format: the
        // result is byte-identical to the sequential fill (there is a test
        // for exactly that), so the sea cannot move because of a scheduler.
        let workers = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
            .min(stride);
        if workers <= 1 {
            return self.fill_vertex_rows(vertices, 0);
        }
        let rows_per_worker = stride.div_ceil(workers);
        let bounds: Vec<Aabb> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (chunk_index, chunk) in vertices.chunks_mut(rows_per_worker * stride).enumerate() {
                let first_row = chunk_index * rows_per_worker;
                handles.push(scope.spawn(move || self.fill_vertex_rows(chunk, first_row)));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("an ocean row worker panicked"))
                .collect()
        });

        // min/max are associative and commutative, so merging the workers'
        // boxes in any order gives the same box the sequential fill returns.
        bounds.into_iter().fold(
            Aabb::new(Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |merged, box_| Aabb::new(merged.min.min(box_.min), merged.max.max(box_.max)),
        )
    }

    /// Fill the rows starting at `first_row` and return their bounding box.
    ///
    /// The row offset is explicit because a worker owns a slice of the grid,
    /// not the whole one: the world-space Z of a row comes from its absolute
    /// row number, and a slice that counted from zero would draw every worker's
    /// chunk on top of the first one.
    fn fill_vertex_rows(&self, vertices: &mut [Vertex], first_row: usize) -> Aabb {
        let stride = self.segments as usize + 1;
        let half = self.size * 0.5;
        let step = self.size / self.segments as f32;
        let crest_extent = self.waves.max_height().max(1e-4);
        let mut min = Vec3::splat(f32::MAX);
        let mut max = Vec3::splat(f32::MIN);

        for (local_row, row_vertices) in vertices.chunks_mut(stride).enumerate() {
            let row = first_row + local_row;
            let z = self.center.y - half + row as f32 * step;
            for (col, vertex) in row_vertices.iter_mut().enumerate() {
                let x = self.center.x - half + col as f32 * step;
                let point = Vec3::new(x, 0.0, z);
                let (wave, normal, offset) = self.waves.sample(point);
                let crest = ((wave / crest_extent) * 0.5 + 0.5).clamp(0.0, 1.0);
                let color = OCEAN_DEEP_COLOR.lerp(OCEAN_CREST_COLOR, crest);
                let position = Vec3::new(x + offset.x, self.level + wave, z + offset.y);

                min = min.min(position);
                max = max.max(position);

                *vertex = Vertex::new(position)
                    .with_normal(normal)
                    // The water shader evaluates the wave field at the
                    // *source* position. The displaced vertex no longer
                    // maps one-to-one to the wave phase, and using its
                    // world XZ would shift the normals, foam and ripples
                    // relative to the crests they belong to.
                    .with_tex_coord(Vec2::new(x, z))
                    // Alpha is the normalised crest height. The water shader
                    // uses it to place foam and the shallow-water tint without
                    // needing to know the wave envelope.
                    .with_color(Vec4::new(color.x, color.y, color.z, crest));
            }
        }

        Aabb::new(min, max)
    }
}

impl Default for Ocean {
    fn default() -> Self {
        Self::new(OCEAN_SIZE, OCEAN_SEGMENTS, OCEAN_LEVEL)
    }
}

/// The ocean as a drawable mesh: wave field, CPU vertices, GPU buffers.
///
/// The mesh's cached bounds are computed once, at construction, for the
/// patch centred on the origin. Recentring does NOT refresh them — the
/// geometry pass draws every item it was built with and never re-culls
/// (`Scene::cull` runs only inside `items_for_scene`), so a moved patch
/// keeps drawing wherever its vertices are, and the stale bounds are
/// metadata, not a cull decision. Nothing mutates a mesh under its `Arc`.
pub struct OceanMesh {
    ocean: Ocean,
    mesh: Arc<Mesh>,
    vertex_buffer: Arc<Buffer>,
    vertices: Vec<Vertex>,
    last_center: Vec2,
    /// Last wave clock used for the uploaded vertices. A connected client can
    /// receive several frames inside one server tick; rebuilding those frames
    /// would upload identical vertices, so the time is compared just like the
    /// centre.
    last_time: f64,
    /// Stage III / 6.4: the weather the uploaded vertices were built with. A
    /// mid-frame storm must rebuild the grid even when the server clock has
    /// not advanced — otherwise the hull floats on the old sea for a tick.
    last_weather: Option<rfs_core::weather::WeatherState>,
}

impl OceanMesh {
    /// Build the grid and its GPU buffers.
    ///
    /// The vertex buffer is host-visible on purpose. The grid changes every
    /// frame, and the mesh path's one-shot staging upload (`cpu_visible =
    /// false`) would submit and wait on a transfer every frame; a mapped
    /// buffer turns the update into a memcpy and a flush.
    pub fn new(device: &Device, ocean: Ocean) -> RhiResult<Self> {
        let (vertices, indices) = ocean.build_geometry();

        let vertex_size = (vertices.len() * std::mem::size_of::<Vertex>()) as u64;
        let vertex_buffer = device.create_buffer(
            vertex_size,
            BufferUsage::VERTEX | BufferUsage::TRANSFER_DST | BufferUsage::TRANSFER_SRC,
            true,
        )?;
        device.upload_buffer(&vertex_buffer, &vertices)?;

        let mut mesh = Mesh::new("ocean")
            .with_vertices(vertices.clone())
            .with_indices(indices);
        // The index buffer is static; the ordinary mesh path is correct for
        // it. The vertex buffer is replaced afterwards with the host-visible
        // one the per-frame update writes into.
        mesh.create_index_buffer(device)?;
        mesh.vertex_buffer = Some(Arc::new(vertex_buffer.clone()));

        let last_center = ocean.center;
        let last_time = ocean.waves().time() as f64;
        let last_weather = ocean.waves().weather();
        Ok(Self {
            ocean,
            mesh: Arc::new(mesh),
            vertex_buffer: Arc::new(vertex_buffer),
            vertices,
            last_center,
            last_time,
            last_weather,
        })
    }

    /// Push the current wave field into the GPU buffer.
    ///
    /// Time is advanced by `Ocean::advance_or_stamp` before this call, so the
    /// mesh never owns a second clock. The CPU vertices and bounding box are
    /// kept in sync every frame (#807): Gerstner displacement moves vertices
    /// each frame, so stale bounds can cull a visible ocean patch.
    ///
    /// The two CPU-side vertex vectors (scratch and mesh) are ping-ponged instead of
    /// copied, so each frame rewrites vertices in place and swaps handles rather than
    /// cloning ~50k vertices into the mesh.
    pub fn update(&mut self, device: &Device) -> RhiResult<()> {
        let center_changed = self.ocean.center() != self.last_center;
        let weather = self.ocean.waves().weather();
        let weather_changed = weather != self.last_weather;
        let time = self.ocean.waves().time() as f64;
        if !center_changed && !weather_changed && time == self.last_time {
            return Ok(());
        }
        let bounds = self.ocean.fill_vertices(&mut self.vertices);
        self.last_center = self.ocean.center;
        self.last_time = time;
        self.last_weather = weather;
        let mesh = Arc::make_mut(&mut self.mesh);
        std::mem::swap(&mut mesh.vertices, &mut self.vertices);
        mesh.bounding_box = bounds;
        mesh.bounding_sphere_radius = (bounds.max - bounds.min).length() / 2.0;
        device.upload_buffer(&self.vertex_buffer, &mesh.vertices)
    }

    /// Stamp the sea from the server's clock. The next `update` rebuilds the
    /// vertices because the time changed.
    pub fn set_time(&mut self, seconds: f64) {
        self.ocean.set_time(seconds);
    }

    /// One clock door for the frame loop: the server stamp replaces the frame
    /// dt; an offline scene advances locally. `update` below only uploads.
    pub fn advance_or_stamp(&mut self, delta_time: Duration, server_time: Option<f64>) {
        self.ocean.advance_or_stamp(delta_time, server_time);
    }

    /// Stage III / 6.4: the next `update` rebuilds the vertices when this
    /// differs from the weather the buffer was filled with.
    pub fn set_weather(&mut self, weather: Option<WeatherState>) {
        self.ocean.set_weather(weather);
    }

    pub fn weather(&self) -> Option<WeatherState> {
        self.ocean.weather()
    }

    pub fn ocean(&self) -> &Ocean {
        &self.ocean
    }

    pub fn ocean_mut(&mut self) -> &mut Ocean {
        &mut self.ocean
    }

    pub fn mesh(&self) -> Arc<Mesh> {
        self.mesh.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug #807: the row-parallel rebuild must not change a single vertex.
    ///
    /// The whole point of parallelising the fill is that it removes CPU time
    /// and nothing else. Comparing every vertex of the parallel path against
    /// the sequential one (and the merged bounds against the sequential box)
    /// is what makes that a fact instead of an intention: a worker whose row
    /// offset counted from zero, or a race on the shared wave field, shows up
    /// here as a byte that moved.
    #[test]
    fn the_parallel_grid_is_identical_to_the_sequential_one() {
        let mut ocean = Ocean::from_spec(&OceanSpec::default(), 64.0, 16, -0.5);
        ocean.set_time(3.25);
        let stride = ocean.segments as usize + 1;

        let mut parallel = vec![Vertex::default(); stride * stride];
        let parallel_bounds = ocean.fill_vertices(&mut parallel);

        let mut sequential = vec![Vertex::default(); stride * stride];
        let sequential_bounds = ocean.fill_vertex_rows(&mut sequential, 0);

        assert_eq!(
            parallel.len(),
            sequential.len(),
            "both paths fill the same grid"
        );
        for (index, (left, right)) in parallel.iter().zip(sequential.iter()).enumerate() {
            assert_eq!(
                left.position.to_array(),
                right.position.to_array(),
                "vertex {index} position differs between the two fills"
            );
            assert_eq!(
                left.normal.to_array(),
                right.normal.to_array(),
                "vertex {index} normal differs between the two fills"
            );
            assert_eq!(
                left.color.to_array(),
                right.color.to_array(),
                "vertex {index} colour differs between the two fills"
            );
        }
        assert_eq!(
            parallel_bounds.min.to_array(),
            sequential_bounds.min.to_array(),
            "the merged bounding box's minimum must match"
        );
        assert_eq!(
            parallel_bounds.max.to_array(),
            sequential_bounds.max.to_array(),
            "the merged bounding box's maximum must match"
        );
    }

    #[test]
    fn the_grid_has_the_documented_counts() {
        let ocean = Ocean::new(100.0, 4, -1.0);
        let (vertices, indices) = ocean.build_geometry();
        assert_eq!(vertices.len(), 25, "5 x 5 vertices");
        assert_eq!(indices.len(), 4 * 4 * 6, "two triangles per cell");
        assert!(
            indices
                .iter()
                .all(|index| (*index as usize) < vertices.len()),
            "every index must point inside the grid"
        );
    }

    #[test]
    fn indices_follow_the_vertex_grid_not_the_cell_stride() {
        let ocean = Ocean::new(10.0, 4, 0.0);
        let (_, indices) = ocean.build_geometry();
        let stride = 5u32;

        // The first cell of the first row: (0,0), (0,1), (1,0), (1,1).
        assert_eq!(&indices[..6], &[0, stride, 1, 1, stride, stride + 1]);
        // The second cell of the same row shifts by one column.
        assert_eq!(
            &indices[6..12],
            &[1, stride + 1, 2, 2, stride + 1, stride + 2]
        );
        // The first cell of the second row starts at vertex `stride`, not at
        // `segments` — the one-off that produced skewed triangles.
        let second_row = 4 * 6;
        assert_eq!(
            &indices[second_row..second_row + 6],
            &[
                stride,
                stride + stride,
                stride + 1,
                stride + 1,
                stride + stride,
                stride + stride + 1
            ]
        );
    }

    #[test]
    fn a_cleared_sea_samples_its_level() {
        let mut ocean = Ocean::new(100.0, 4, -0.9);
        ocean.waves_mut().clear_waves();
        assert_eq!(ocean.height_at(12.0, -7.0), -0.9);
        assert_eq!(ocean.normal_at(12.0, -7.0), Vec3::Y);
    }

    /// Stage III / 6.3: the drawn ocean is built from the shared spec and can
    /// be stamped from the server clock without advancing a local frame dt.
    #[test]
    fn an_authoritative_ocean_carries_the_shared_spec_and_clock() {
        let mut spec = OceanSpec::default();
        spec.time_phase = 0.4;
        let mut ocean = Ocean::from_spec(&spec, 40.0, 4, -0.9);
        assert_eq!(ocean.waves().spec(), Some(&spec));

        ocean.set_time(2.0);
        let expected = rfs_core::ocean::ocean_time(2.4) as f32;
        assert!((ocean.waves().time() - expected).abs() < 1e-6);
        let calm = Ocean::from_spec(&OceanSpec::calm(), 40.0, 4, -0.9);
        assert_eq!(calm.height_at(3.0, 7.0), -0.9);
    }

    /// The queried height must be the server's height field, not an inversion
    /// of the visual Gerstner displacement: the server integrates the hull
    /// against `sample(x, z)` without moving the query sideways.
    #[test]
    fn the_queried_height_is_the_authoritative_height_field() {
        let mut spec = OceanSpec::default();
        spec.time_phase = 0.4;
        let mut ocean = Ocean::from_spec(&spec, 40.0, 4, -0.9);
        ocean.set_time(3.0);
        let (x, z) = (11.0f32, -6.0f32);

        let server = -0.9 + rfs_core::ocean::surface_height(&spec, 3.0, x as f64, z as f64) as f32;
        assert!(
            (ocean.height_at(x, z) - server).abs() < 1e-3,
            "client {} != authoritative {server}",
            ocean.height_at(x, z)
        );

        // The point really is displaced, so the old fixed-point inversion
        // would have sampled a different place and this test would catch it.
        let displacement = ocean
            .waves()
            .get_horizontal_displacement(Vec3::new(x, 0.0, z));
        assert!(
            displacement.length() > 1e-2,
            "the test point has no displacement to discriminate: {displacement:?}"
        );
        let displaced_source = Vec3::new(x - displacement.x, 0.0, z - displacement.y);
        assert!(
            (ocean.waves().get_height(displaced_source)
                - ocean.waves().get_height(Vec3::new(x, 0.0, z)))
            .abs()
                > 1e-3,
            "the inverted sample would have been the same height"
        );
    }

    /// Stage III / 6.4: a storm reaches the drawn sea through the one wave
    /// system; `None` is the negative control that restores 6.3 exactly.
    #[test]
    fn a_match_weather_changes_the_drawn_surface_and_can_be_removed() {
        use rfs_core::weather::WeatherState;

        let spec = OceanSpec::default();
        let mut ocean = Ocean::from_spec(&spec, 40.0, 4, -0.9);
        ocean.set_time(3.0);
        let before = ocean.height_at(11.0, -6.0);
        let authored = ocean.waves().shader_waves();

        let storm = WeatherState {
            storm_force: 0.9,
            ..WeatherState::calm()
        }
        .sanitized();
        ocean.set_weather(Some(storm));
        assert_eq!(ocean.weather(), Some(storm));
        assert_eq!(ocean.waves().spec(), Some(&spec));
        assert_ne!(ocean.waves().shader_waves(), authored);

        ocean.set_weather(None);
        assert_eq!(ocean.weather(), None);
        assert!((ocean.height_at(11.0, -6.0) - before).abs() < 1e-5);
        assert_eq!(ocean.waves().shader_waves(), authored);
    }

    #[test]
    fn every_vertex_is_finite_and_the_heights_follow_the_wave_field() {
        let mut ocean = Ocean::new(40.0, 8, -0.9);
        ocean.update(Duration::from_secs_f32(1.25));
        let (vertices, _) = ocean.build_geometry();
        let extent = ocean.waves().max_height() + 1e-3;

        for vertex in &vertices {
            assert!(
                vertex.position.is_finite(),
                "position {:?}",
                vertex.position
            );
            assert!(vertex.normal.is_finite(), "normal {:?}", vertex.normal);
            assert!(
                (vertex.position.y - ocean.level()).abs() <= extent,
                "height {} escaped the wave envelope {}",
                vertex.position.y,
                extent
            );
            assert!(vertex.normal.y >= 0.0, "a surface normal points down");
        }

        // The centre of the grid is a real sample of the same field, not a
        // separately invented height. The vertex has been displaced sideways,
        // so compare it with the height at its *source* position, not at the
        // world origin.
        let stride = ocean.segments() as usize + 1;
        let centre = &vertices[(stride / 2) * stride + stride / 2];
        let source_height = ocean.level() + ocean.waves().get_height(Vec3::ZERO);
        assert!((centre.position.y - source_height).abs() < 1e-5);
    }

    #[test]
    fn a_recentred_patch_keeps_the_field_and_moves_the_window() {
        // The wave field is anchored to the world: moving the drawn patch
        // must not change the height the field reports at a given world
        // point, only where the finite grid sits.
        let mut ocean = Ocean::new(40.0, 4, -0.9);
        ocean.update(Duration::from_secs_f32(1.25));
        let world_point = Vec3::new(3.0, 0.0, 7.0);
        let height_before = ocean.height_at(world_point.x, world_point.z);
        let (vertices_before, _) = ocean.build_geometry();

        // A whole-cell offset (3 cells in x, 2 in z, step 10 m): the new
        // grid's source positions sit on the SAME source lattice the old
        // grid used, so the overlap of the two windows must draw identically
        // — the sea does not swim under the camera.
        ocean.set_center(Vec2::new(30.0, -20.0));
        let (vertices_after, _) = ocean.build_geometry();
        let stride = ocean.segments() as usize + 1;

        // new(row, col) samples the same source as old(row - 2, col + 3).
        for row in 2..=4usize {
            for col in 0..=1usize {
                let old = &vertices_before[(row - 2) * stride + col + 3];
                let new = &vertices_after[row * stride + col];
                assert!(
                    new.position.abs_diff_eq(old.position, 1e-5),
                    "the overlap moved: new {:?} vs old {:?}",
                    new.position,
                    old.position
                );
                assert!(new.normal.abs_diff_eq(old.normal, 1e-5));
                assert!(new.tex_coord.abs_diff_eq(old.tex_coord, 1e-5));
            }
        }

        // The field still answers heights at the same world position, and
        // the moved window covers the moved centre.
        assert!(
            (ocean.height_at(world_point.x, world_point.z) - height_before).abs() < 1e-5,
            "the field moved with the patch"
        );
        let centre_vertex = &vertices_after[(stride / 2) * stride + stride / 2];
        let patch_centre = Vec2::new(centre_vertex.position.x, centre_vertex.position.z);
        assert!(
            patch_centre.abs_diff_eq(ocean.center(), ocean.size() / ocean.segments() as f32),
            "the grid centre drifted: {:?} vs {:?}",
            patch_centre,
            ocean.center()
        );
    }

    #[test]
    fn recenter_toward_snaps_to_cells_and_waits_until_needed() {
        let mut ocean = Ocean::new(600.0, 224, OCEAN_LEVEL);
        // Inside a quarter of the patch: nothing moves.
        assert!(!ocean.recenter_toward(Vec3::new(10.0, 0.0, 10.0)));
        assert_eq!(ocean.center(), Vec2::ZERO);

        // Past the threshold: the centre lands on a whole-cell multiple, so
        // the vertices keep world positions they already had.
        assert!(ocean.recenter_toward(Vec3::new(400.0, 0.0, -320.0)));
        let cell = 600.0 / 224.0;
        assert!(
            (ocean.center().x / cell).fract().abs() < 1e-4,
            "the centre is not on the cell grid: {:?}",
            ocean.center()
        );
        assert!(
            (ocean.center().y / cell).fract().abs() < 1e-4,
            "the centre is not on the cell grid: {:?}",
            ocean.center()
        );
        let expected = Vec2::new(
            (400.0 / cell).round() * cell,
            (-320.0 / cell).round() * cell,
        );
        assert!(
            ocean.center().abs_diff_eq(expected, 1e-3),
            "{:?} vs {:?}",
            ocean.center(),
            expected
        );
    }

    #[test]
    fn the_wave_scale_moves_the_whole_surface() {
        let mut ocean = Ocean::new(40.0, 4, -0.9);
        // Sample the source field directly: with Gerstner displacement the
        // world point that maps to a given source moves with the scale, so a
        // fixed world query is no longer exactly linear.
        let point = Vec3::new(3.0, 0.0, 7.0);
        let calm = ocean.waves().get_height(point);

        ocean.waves_mut().set_height_scale(2.0);
        let rough = ocean.waves().get_height(point);
        assert!(
            (rough - 2.0 * calm).abs() < 1e-5,
            "calm {calm}, rough {rough}"
        );
    }

    #[test]
    fn the_crest_colour_is_brighter_than_the_trough() {
        assert!(OCEAN_CREST_COLOR.length() > OCEAN_DEEP_COLOR.length());
    }
}
