//! Direct3D 12 command translation: recorded [`Command`]s to `ID3D12GraphicsCommandList`.
//!
//! The submit is sequential per the M1/M2 plan (Баг№706): one allocator and
//! one list, reset, recorded, closed, executed and fenced one call after
//! another — so the recorder emits only the calls inside the buffer; the
//! device owns reset/close/execute (see `D3D12Device::submit_sequential`,
//! which every `submit_commands` submission rides).
//!
//! Deliberately narrow, in the shape of the Vulkan translator: the copy and
//! state commands are translated, the render path (M3, Баг№707) is translated
//! on top of the same state tracker — one pass in flight, targets driven
//! through tracked transitions — and the compute path (M4, Баг№708) is
//! refused rather than skipped. A silently dropped command draws a wrong
//! picture and looks like a flaky GPU to whoever hunts it.
//!
//! State tracking: D3D12's `ResourceBarrier` must name the resource's exact
//! current `StateBefore`. The recorder therefore tracks one state belief per
//! touched handle inside a list, seeded from the resource's home state —
//! the state its entry recorded at creation (`COMMON` for every DEFAULT
//! heap texture and device-local buffer); and it stays honest to the D3D12
//! heap contract that pins a heap's resources: an UPLOAD-heap resource is
//! born in GENERIC_READ and never transitions (`GENERIC_READ` already
//! contains `COPY_SOURCE`), a READBACK-heap resource is born in COPY_DEST
//! and similarly stays — those two never take a barrier here. Within the
//! list, whatever it records becomes the new truth. A transition whose
//! declared use disagrees with that belief is recorded from the tracker:
//! the D3D12 transition barrier is scoped to the resource, not to a stage
//! pair or a layout declaration, and between contradictory witnesses the
//! tracker is the one that stands behind what was actually recorded.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::collections::HashMap;

use super::convert;
use super::descriptor::DescriptorKind;
use super::device::{D3D12Device, GraphicsPipelineEntry};
use crate::command::commands::Command;
use crate::command::pass::render::LoadOp;
use crate::error::{RhiError, RhiResult};
use crate::resource::TextureDesc;
use crate::types::{
    AccessFlags, ClearValue, IndexType, Rect2D, TextureAspectFlags, TextureDimensions,
};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12GraphicsCommandList, ID3D12Resource, D3D12_BOX, D3D12_CLEAR_FLAGS,
    D3D12_CLEAR_FLAG_DEPTH, D3D12_CLEAR_FLAG_STENCIL, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_INDEX_BUFFER_VIEW, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_UAV,
    D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_UAV_BARRIER, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_VERTEX_BUFFER_VIEW, D3D12_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};

/// One render pass in flight: the textures the begin moved into their
/// render states (`resource`, tracked handle, the state they were moved to,
/// and the state the pass's own description says they end in).
/// `EndRenderPass` restores that final state through the same tracker:
/// COMMON for a pass that declares nothing, PRESENT for a presentation pass
/// (which is the state DXGI's `Present` requires), and so on.
struct ActivePass {
    targets: Vec<(
        ID3D12Resource,
        u64,
        D3D12_RESOURCE_STATES,
        D3D12_RESOURCE_STATES,
    )>,
}

/// Per-resource subresource transition tracking.
///
/// Most resources stay `Uniform`. A partial-subresource texture barrier
/// promotes the resource to `Mixed`, which tracks per-subresource states so
/// subsequent barriers can emit correct D3D12 `StateBefore` values.
#[derive(Clone, Debug)]
enum ResourceState {
    Uniform(D3D12_RESOURCE_STATES),
    /// Per-subresource states. When created by this recorder, the map contains
    /// all known subresources for the resource.
    Mixed(HashMap<u32, D3D12_RESOURCE_STATES>),
}

/// The device-wide belief about every tracked resource's current state.
///
/// D2: this used to be a plain field of a per-submit `Recorder`, seeded from
/// each resource's *home* state. That is only right before the first use:
/// `EndRenderPass` leaves an attachment in its final layout (a back buffer in
/// PRESENT), and the next list then declared the wrong `StateBefore`. The
/// device owns one tracker and every submit starts from it; only a fully
/// recorded list commits its result back.
#[derive(Clone, Debug, Default)]
pub(crate) struct StateTracker {
    states: HashMap<u64, ResourceState>,
}

impl StateTracker {
    /// The state of `handle` when it is uniformly known.
    pub(crate) fn uniform(&self, handle: u64) -> Option<D3D12_RESOURCE_STATES> {
        match self.states.get(&handle) {
            Some(ResourceState::Uniform(state)) => Some(*state),
            _ => None,
        }
    }

    /// Drop the belief about a destroyed resource (its handle is never
    /// reused, so a stale entry would only grow the map).
    pub(crate) fn forget(&mut self, handle: u64) {
        self.states.remove(&handle);
    }

    /// Test hook: record a belief without recording a GPU barrier. The real
    /// transitions go through `go`, which needs a live command list.
    #[cfg(test)]
    pub(crate) fn set_uniform(&mut self, handle: u64, state: D3D12_RESOURCE_STATES) {
        self.states.insert(handle, ResourceState::Uniform(state));
    }

    fn resource_state(&mut self, handle: u64, home: D3D12_RESOURCE_STATES) -> &mut ResourceState {
        self.states
            .entry(handle)
            .or_insert(ResourceState::Uniform(home))
    }

    /// Record a whole-resource transition to `after` and update the tracker.
    ///
    /// Heap-bound resources are skipped entirely: an UPLOAD-heap resource
    /// lives and dies in GENERIC_READ (which already contains COPY_SOURCE),
    /// a READBACK-heap one in COPY_DEST (which is the copy destination) —
    /// the D3D12 heap contract refuses any transition out of those states,
    /// and every copy use these commands make is already covered by them.
    /// For movable resources the tracker is the only before-state this list
    /// can stand behind. Redundant barriers (already believed to be `after`)
    /// are dropped: `StateBefore == StateAfter` is rejected by D3D12.
    pub(crate) fn go(
        &mut self,
        device: &D3D12Device,
        list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        handle: u64,
        home: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        if heap_stuck(home) {
            return;
        }
        let state = self.resource_state(handle, home).clone();
        match state {
            ResourceState::Uniform(before) => {
                if before == after {
                    return;
                }
                device.transition(list, resource, before, after);
                self.states.insert(handle, ResourceState::Uniform(after));
            }
            ResourceState::Mixed(subs) => {
                let mut any = false;
                for (subresource, before) in subs.iter() {
                    if *before != after {
                        device.transition_subresource(list, resource, *subresource, *before, after);
                        any = true;
                    }
                }
                if any || !subs.is_empty() {
                    self.states.insert(handle, ResourceState::Uniform(after));
                }
            }
        }
    }

    /// Transition specific subresources. If the range covers all subresources,
    /// this collapses to a whole-resource transition and keeps tracker uniform.
    // The arguments are the transition's whole context (device, list,
    // resource, tracked handle, heap home, target, subresource window); a
    // bundle struct for one internal call site would obscure more than it saves.
    #[allow(clippy::too_many_arguments)]
    fn go_subresources(
        &mut self,
        device: &D3D12Device,
        list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        handle: u64,
        home: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
        subresources: &[u32],
        total_subresources: u32,
    ) {
        if heap_stuck(home) || subresources.is_empty() {
            return;
        }
        // Full coverage: keep the efficient whole-resource path and uniform
        // tracker representation.
        let full_coverage =
            total_subresources > 0 && subresources.len() as u32 == total_subresources && {
                // Defend against duplicate/out-of-range lists: only treat as
                // full coverage when every expected subresource is present.
                let mut seen = vec![false; total_subresources as usize];
                let mut ok = true;
                for &s in subresources {
                    if s >= total_subresources {
                        ok = false;
                        break;
                    }
                    seen[s as usize] = true;
                }
                ok && seen.into_iter().all(|v| v)
            };
        if full_coverage {
            self.go(device, list, resource, handle, home, after);
            return;
        }

        let current = self.resource_state(handle, home).clone();
        let mut subs = match current {
            ResourceState::Uniform(before) => {
                let mut map = HashMap::with_capacity(total_subresources.max(1) as usize);
                for s in 0..total_subresources {
                    map.insert(s, before);
                }
                map
            }
            ResourceState::Mixed(map) => map,
        };

        for &subresource in subresources {
            let before = subs.get(&subresource).copied().unwrap_or(home);
            if before == after {
                continue;
            }
            device.transition_subresource(list, resource, subresource, before, after);
            subs.insert(subresource, after);
        }

        // Collapse to uniform if every tracked subresource ended up in the same state.
        if !subs.is_empty() && subs.values().all(|s| *s == after) {
            self.states.insert(handle, ResourceState::Uniform(after));
        } else {
            self.states.insert(handle, ResourceState::Mixed(subs));
        }
    }
}

/// The recorder for one submitted list.
struct Recorder<'a> {
    list: &'a ID3D12GraphicsCommandList,
    device: &'a D3D12Device,
    /// The device's state belief (D2), snapshotted at the start and committed
    /// back only when the whole list recorded.
    tracker: StateTracker,
    /// The pass whose targets sit in the render states, for EndRenderPass.
    active_pass: Option<ActivePass>,
    /// The graphics pipeline the draw state carries: its input-layout
    /// strides feed `BindVertexBuffers`.
    pipeline: Option<GraphicsPipelineEntry>,
    /// The currently bound index-buffer view, when one is bound.
    index_view: Option<D3D12_INDEX_BUFFER_VIEW>,
    /// `SetDescriptorHeaps` is a per-list binding, not a per-set one: the
    /// two shader-visible heaps are bound the first time a set binds.
    heaps_set: bool,
    /// Whether a compute pipeline is bound. D3D12 refuses a dispatch without
    /// one when the list closes, so the recorder says it at the dispatch.
    compute_pipeline_bound: bool,
    /// Temporary RTV/DSV slots the list used for standalone clears. D4: they
    /// are handed to the caller (and rewound after the submit) instead of
    /// being freed at record time, because the GPU reads the descriptor only
    /// when the list executes.
    deferred_frees: &'a mut Vec<(DescriptorKind, usize)>,
}

impl Recorder<'_> {
    /// Record a whole-resource transition through the persistent tracker.
    fn go(
        &mut self,
        resource: &ID3D12Resource,
        handle: u64,
        home: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        self.tracker
            .go(self.device, self.list, resource, handle, home, after);
    }

    /// Transition specific subresources through the persistent tracker.
    fn go_subresources(
        &mut self,
        resource: &ID3D12Resource,
        handle: u64,
        home: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
        subresources: &[u32],
        total_subresources: u32,
    ) {
        self.tracker.go_subresources(
            self.device,
            self.list,
            resource,
            handle,
            home,
            after,
            subresources,
            total_subresources,
        );
    }

    /// One global UAV barrier — the D3D12 answer to memory barriers that
    /// name unordered access: a fence over every UAV write the list made so
    /// far, rather than one per resource.
    fn uav_barrier(&self) {
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        unsafe { self.list.ResourceBarrier(&[barrier]) };
    }
}

/// The D3D12 heap contract, as a predicate: UPLOAD-heap resources are born
/// in GENERIC_READ and READBACK-heap ones in COPY_DEST — the documented
/// `CreateCommittedResource` initial states for those heaps — and the
/// runtime refuses transition barriers on them. Nothing recorded anywhere
/// in this list moves them, and the copy actions of both directions (a
/// source read through GENERIC_READ's COPY_SOURCE bit, a destination write
/// through COPY_DEST) need no state of their own.
fn heap_stuck(home: D3D12_RESOURCE_STATES) -> bool {
    home == D3D12_RESOURCE_STATE_GENERIC_READ || home == D3D12_RESOURCE_STATE_COPY_DEST
}

/// Replay `commands` onto an open `list`. Called from
/// `D3D12Device::submit_commands` with the freshly reset sequential list.
///
/// `deferred_frees` receives the temporary RTV/DSV slots the list used
/// (D4): the caller rewinds them after the submit completed, because the GPU
/// reads those descriptors when the list executes, not when it is recorded.
///
/// `tracker` is the device's belief, lent by the submit for the duration of
/// the recording (BUGS №1067): it is updated in place only after every
/// command replayed. The caller commits it only after the list actually
/// executed (D2) - committing here would record transitions of a list whose
/// `Close` can still fail, and the device would then believe in barriers the
/// GPU never saw.
pub(crate) fn record(
    list: &ID3D12GraphicsCommandList,
    device: &D3D12Device,
    tracker: &mut StateTracker,
    commands: &[Command],
    deferred_frees: &mut Vec<(DescriptorKind, usize)>,
) -> RhiResult<()> {
    let mut rec = Recorder {
        list,
        device,
        // D2: start from the device's belief, not from each resource's home
        // state: a previous list may have left an attachment in its final
        // layout (PRESENT for a back buffer).
        tracker: std::mem::take(tracker),
        active_pass: None,
        pipeline: None,
        index_view: None,
        heaps_set: false,
        compute_pipeline_bound: false,
        deferred_frees,
    };
    for command in commands {
        replay(&mut rec, command)?;
    }
    // D2: only a fully recorded list has a tracker worth committing; the
    // abort path above never executed, so its transitions must not become
    // the device's belief.
    *tracker = rec.tracker;
    Ok(())
}

fn replay(rec: &mut Recorder<'_>, command: &Command) -> RhiResult<()> {
    // Bug №229: cheap bounds/parameter validation before D3D12 recording.
    command.validate()?;
    match command {
        // ---------- the M3 graphics path (Баг№707) ----------
        Command::BeginRenderPass(info) => {
            if rec.active_pass.is_some() {
                return Err(RhiError::BackendError(
                    "BeginRenderPass records into a pass already in flight; \
                     the list supports one pass at a time"
                        .into(),
                ));
            }
            let Some(fb_gpu) = info.framebuffer.backend() else {
                return Err(RhiError::BackendError(
                    "the render pass's framebuffer has no GPU backing".into(),
                ));
            };
            let fb = rec.device.framebuffer_entry(fb_gpu.handle)?;
            let Some(pass_gpu) = info.render_pass.backend() else {
                return Err(RhiError::BackendError(
                    "the begin's render pass has no GPU backing".into(),
                ));
            };
            let pass = rec.device.pass_description(pass_gpu.handle)?;
            if info.clear_values.len() > pass.attachments.len() {
                return Err(RhiError::BackendError(format!(
                    "the begin names {} clear values for {} attachments; the \
                     values are positional, so there is nothing for the rest \
                     to sit on",
                    info.clear_values.len(),
                    pass.attachments.len()
                )));
            }

            // The begins' clear values decode before anything is recorded:
            // a kind mismatch at position 5 must kill the begin, not draw
            // its first four targets and throw the rest away.
            let mut clears: Vec<PassClear> = Vec::new();
            // The state each attachment ends the pass in, by tracked handle.
            let mut finals: HashMap<u64, D3D12_RESOURCE_STATES> = HashMap::new();
            let mut colour_ord = 0usize;
            for (index, attachment) in pass.attachments.iter().enumerate() {
                // Recorded before the clear bookkeeping below, which skips
                // most attachments.
                let final_state = convert::texture_state(attachment.final_layout);
                if convert::typeless_base(attachment.format).is_some() {
                    if let Some(handle) = fb.dsv_handle {
                        finals.insert(handle, final_state);
                    }
                    if attachment.load_op != LoadOp::Clear {
                        continue;
                    }
                    let Some(ClearValue::DepthStencil { depth, stencil }) =
                        info.clear_values.get(index)
                    else {
                        return Err(RhiError::BackendError(format!(
                            "the pass loads depth attachment {} Clear, but the \
                             clear value at that position is not a DepthStencil \
                             one",
                            index
                        )));
                    };
                    let Some(slot) = fb.dsv_slot else {
                        return Err(RhiError::InternalError(
                            "the pass clears a depth attachment, its \
                             framebuffer reserved no DSV slot"
                                .into(),
                        ));
                    };
                    clears.push(PassClear::Depth {
                        slot,
                        depth: *depth,
                        stencil: *stencil,
                        stencil_plane: matches!(
                            attachment.format,
                            crate::types::Format::D24_UNORM_S8_UINT
                                | crate::types::Format::D32_SFLOAT_S8_UINT
                        ),
                    });
                } else {
                    let Some(slot) = fb.rtv_slots.get(colour_ord).copied() else {
                        return Err(RhiError::InternalError(format!(
                            "the pass declares colour attachment {} beyond the \
                             {} RTVs its framebuffer reserves",
                            index,
                            fb.rtv_slots.len()
                        )));
                    };
                    if let Some(handle) = fb.rtv_handles.get(colour_ord) {
                        finals.insert(*handle, final_state);
                    }
                    colour_ord += 1;
                    if attachment.load_op != LoadOp::Clear {
                        continue;
                    }
                    let Some(ClearValue::Color { r, g, b, a }) = info.clear_values.get(index)
                    else {
                        return Err(RhiError::BackendError(format!(
                            "the pass loads colour attachment {} Clear, but the \
                             clear value at that position is not a Colour one",
                            index
                        )));
                    };
                    clears.push(PassClear::Colour {
                        slot,
                        colour: [*r, *g, *b, *a],
                    });
                }
            }

            // The targets transit their tracked textures into the render
            // states. A heap-pinned home has no transition in it and no
            // render-target use either: the refusal is spoken here, not left
            // for the driver's validation text (the №744 lesson).
            let mut targets: Vec<(
                ID3D12Resource,
                u64,
                D3D12_RESOURCE_STATES,
                D3D12_RESOURCE_STATES,
            )> = Vec::with_capacity(fb.rtv_handles.len() + fb.dsv_handle.iter().count());
            for handle in fb.rtv_handles.iter().copied() {
                let (resource, tracked, home) = target_of(rec.device, handle)?;
                let after = D3D12_RESOURCE_STATE_RENDER_TARGET;
                rec.go(&resource, tracked, home, after);
                let final_state = finals
                    .get(&handle)
                    .copied()
                    .unwrap_or(D3D12_RESOURCE_STATE_COMMON);
                targets.push((resource, tracked, after, final_state));
            }
            if let Some(handle) = fb.dsv_handle {
                let (resource, tracked, home) = target_of(rec.device, handle)?;
                let after = D3D12_RESOURCE_STATE_DEPTH_WRITE;
                rec.go(&resource, tracked, home, after);
                let final_state = finals
                    .get(&handle)
                    .copied()
                    .unwrap_or(D3D12_RESOURCE_STATE_COMMON);
                targets.push((resource, tracked, after, final_state));
            }

            // The pass binds its descriptors by pointer once: the RTV/DSV
            // slots were allocated at framebuffer creation.
            let rtv_cpus: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = fb
                .rtv_slots
                .iter()
                .map(|slot| rec.device.heaps().cpu(DescriptorKind::Rtv, *slot))
                .collect();
            let dsv_cpu: Option<D3D12_CPU_DESCRIPTOR_HANDLE> = fb
                .dsv_slot
                .map(|slot| rec.device.heaps().cpu(DescriptorKind::Dsv, slot));
            unsafe {
                rec.list.OMSetRenderTargets(
                    rtv_cpus.len() as u32,
                    if rtv_cpus.is_empty() {
                        None
                    } else {
                        Some(rtv_cpus.as_ptr())
                    },
                    false,
                    dsv_cpu.as_ref().map(std::ptr::from_ref),
                );
            }

            // Then the clears: whole-target view clear depths and colours,
            // as D3D12 has no per-pass load at all.
            for clear in &clears {
                match clear {
                    PassClear::Colour { slot, colour } => {
                        let cpu = rec.device.heaps().cpu(DescriptorKind::Rtv, *slot);
                        unsafe { rec.list.ClearRenderTargetView(cpu, colour, None) };
                    }
                    PassClear::Depth {
                        slot,
                        depth,
                        stencil,
                        stencil_plane,
                    } => {
                        let cpu = rec.device.heaps().cpu(DescriptorKind::Dsv, *slot);
                        let flags = if *stencil_plane {
                            D3D12_CLEAR_FLAGS(D3D12_CLEAR_FLAG_DEPTH.0 | D3D12_CLEAR_FLAG_STENCIL.0)
                        } else {
                            D3D12_CLEAR_FLAG_DEPTH
                        };
                        unsafe {
                            rec.list
                                .ClearDepthStencilView(cpu, flags, *depth, *stencil as u8, None)
                        };
                    }
                }
            }

            rec.active_pass = Some(ActivePass { targets });
            Ok(())
        }

        Command::EndRenderPass => {
            let Some(flight) = rec.active_pass.take() else {
                return Err(RhiError::BackendError(
                    "EndRenderPass closes no begin: the list is outside a \
                     render pass"
                        .into(),
                ));
            };
            for (resource, handle, after, final_state) in &flight.targets {
                // The pass's own final layout, not a blanket COMMON: a
                // presentation pass ends in PRESENT and DXGI's Present reads
                // exactly that.
                rec.go(resource, *handle, *after, *final_state);
            }
            Ok(())
        }

        Command::BindGraphicsPipeline(pipeline) => {
            let gpu = pipeline.backend().ok_or_else(|| {
                RhiError::BackendError("the graphics pipeline has no GPU backing".into())
            })?;
            let entry = rec.device.pipeline_entry(gpu.handle)?;
            unsafe {
                rec.list
                    .SetGraphicsRootSignature(Some(entry.root_signature()));
                rec.list.SetPipelineState(Some(entry.pso()));
                rec.list.IASetPrimitiveTopology(entry.topology());
            }
            let viewports: Vec<D3D12_VIEWPORT> = entry
                .viewports()
                .iter()
                .map(|v| D3D12_VIEWPORT {
                    TopLeftX: v.x,
                    TopLeftY: v.y,
                    Width: v.width,
                    Height: v.height,
                    MinDepth: v.min_depth,
                    MaxDepth: v.max_depth,
                })
                .collect();
            if !viewports.is_empty() {
                unsafe { rec.list.RSSetViewports(&viewports) };
            }
            let scissors: Vec<RECT> = entry
                .scissors()
                .iter()
                .map(|s| RECT {
                    left: s.offset.x,
                    top: s.offset.y,
                    right: s.offset.x.saturating_add(s.extent.width as i32),
                    bottom: s.offset.y.saturating_add(s.extent.height as i32),
                })
                .collect();
            if !scissors.is_empty() {
                unsafe { rec.list.RSSetScissorRects(&scissors) };
            }
            unsafe { rec.list.OMSetBlendFactor(Some(&entry.blend_factor())) };
            rec.pipeline = Some(entry);
            Ok(())
        }

        Command::BindDescriptorSets {
            pipeline,
            first_set,
            sets,
        } => {
            let gpu = pipeline.backend().ok_or_else(|| {
                RhiError::BackendError("a descriptor set's pipeline has no GPU backing".into())
            })?;
            let entry = rec.device.pipeline_entry(gpu.handle)?;
            let first = *first_set as usize;
            if first + sets.len() > entry.num_sets() {
                return Err(RhiError::BackendError(format!(
                    "the sets bind at {}: the pipeline declares {} set slots \
                     and {} sets would overtake it",
                    first,
                    entry.num_sets(),
                    sets.len()
                )));
            }
            // The two shader-visible heaps are a per-list binding, bound the
            // first time a set binds — not per set.
            if !rec.heaps_set {
                let heaps = [
                    Some(rec.device.heaps().cbv_srv_uav_heap().clone()),
                    Some(rec.device.heaps().sampler_heap().clone()),
                ];
                unsafe { rec.list.SetDescriptorHeaps(&heaps) };
                rec.heaps_set = true;
            }
            for (offset, set) in sets.iter().enumerate() {
                let Some(set_gpu) = set.backend() else {
                    return Err(RhiError::BackendError(format!(
                        "descriptor set {} has no GPU backing",
                        first + offset
                    )));
                };
                let set_entry = rec.device.set_entry(set_gpu.handle)?;
                let parameter = first_set + offset as u32;
                // One table per set: the set's block sits in exactly one
                // heap (the layout classification refused the mixed ones),
                // and an empty set binds nothing.
                if let Some(base) = set_entry.block_base() {
                    let gpu_handle = rec.device.heaps().gpu(DescriptorKind::CbvSrvUav, base)?;
                    unsafe {
                        rec.list
                            .SetGraphicsRootDescriptorTable(parameter, gpu_handle)
                    };
                } else if let Some(base) = set_entry.sampler_block_base() {
                    let gpu_handle = rec.device.heaps().gpu(DescriptorKind::Sampler, base)?;
                    unsafe {
                        rec.list
                            .SetGraphicsRootDescriptorTable(parameter, gpu_handle)
                    };
                }
            }
            Ok(())
        }

        Command::BindVertexBuffers {
            first_binding,
            buffers,
        } => {
            let Some(entry) = rec.pipeline.clone() else {
                return Err(RhiError::BackendError(
                    "BindVertexBuffers records with no graphics pipeline \
                     bound: its input layout owns the strides"
                        .into(),
                ));
            };
            let mut views: Vec<D3D12_VERTEX_BUFFER_VIEW> = Vec::with_capacity(buffers.len());
            for (index, (buffer, offset)) in buffers.iter().enumerate() {
                let slot = first_binding + index as u32;
                let Some((_, stride)) = entry
                    .vertex_strides()
                    .iter()
                    .find(|(bound, _)| bound == &slot)
                else {
                    return Err(RhiError::BackendError(format!(
                        "the pipeline binds no vertex input at slot {slot}; \
                         a view has no stride to take"
                    )));
                };
                if stride % 4 != 0 {
                    return Err(RhiError::NotSupported(format!(
                        "the vertex input at slot {slot} strides {stride} \
                         bytes; the input assembler wants four-byte strides"
                    )));
                }
                let gpu = buffer.backend().ok_or_else(|| {
                    RhiError::BackendError("a vertex buffer has no GPU backing".into())
                })?;
                let buffer_entry = rec.device.buffer_entry(gpu.handle)?;
                check_range(*offset, 0, buffer_entry.size(), "vertex buffer")?;
                let space = buffer_entry.size() - *offset;
                if space > u32::MAX as u64 {
                    return Err(RhiError::BackendError(format!(
                        "a vertex buffer view of {space} bytes after offset \
                         {offset} exceeds the u32 bound D3D12's view carries"
                    )));
                }
                let location = unsafe { buffer_entry.resource().GetGPUVirtualAddress() } + *offset;
                views.push(D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: location,
                    SizeInBytes: space as u32,
                    StrideInBytes: *stride,
                });
            }
            unsafe { rec.list.IASetVertexBuffers(*first_binding, Some(&views)) };
            Ok(())
        }

        Command::BindIndexBuffer {
            buffer,
            offset,
            index_type,
        } => {
            let gpu = buffer.backend().ok_or_else(|| {
                RhiError::BackendError("the index buffer has no GPU backing".into())
            })?;
            let entry = rec.device.buffer_entry(gpu.handle)?;
            check_range(*offset, 0, entry.size(), "index buffer")?;
            let space = entry.size() - *offset;
            if space > u32::MAX as u64 {
                return Err(RhiError::BackendError(format!(
                    "an index buffer view of {space} bytes after offset \
                     {offset} exceeds the u32 bound D3D12's view carries"
                )));
            }
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: unsafe { entry.resource().GetGPUVirtualAddress() } + *offset,
                SizeInBytes: space as u32,
                Format: match index_type {
                    IndexType::U16 => DXGI_FORMAT_R16_UINT,
                    IndexType::U32 => DXGI_FORMAT_R32_UINT,
                },
            };
            unsafe { rec.list.IASetIndexBuffer(Some(&view)) };
            rec.index_view = Some(view);
            Ok(())
        }

        Command::Draw {
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        } => {
            if rec.active_pass.is_none() {
                return Err(RhiError::BackendError(
                    "Draw records outside a render pass: a draw commands a \
                     render target, and none is bound"
                        .into(),
                ));
            }
            unsafe {
                rec.list.DrawInstanced(
                    *vertex_count,
                    *instance_count,
                    *first_vertex,
                    *first_instance,
                )
            };
            Ok(())
        }

        Command::DrawIndexed {
            index_count,
            instance_count,
            first_index,
            vertex_offset,
            first_instance,
        } => {
            if rec.active_pass.is_none() {
                return Err(RhiError::BackendError(
                    "DrawIndexed records outside a render pass: a draw \
                     commands a render target, and none is bound"
                        .into(),
                ));
            }
            if rec.index_view.is_none() {
                return Err(RhiError::BackendError(
                    "DrawIndexed records with no index buffer bound".into(),
                ));
            }
            unsafe {
                rec.list.DrawIndexedInstanced(
                    *index_count,
                    *instance_count,
                    *first_index,
                    *vertex_offset,
                    *first_instance,
                )
            };
            Ok(())
        }

        Command::ClearColor {
            texture,
            value,
            rects,
        } => {
            let ClearValue::Color { r, g, b, a } = value else {
                return Err(RhiError::BackendError(
                    "ClearColor names a depth/stencil value; \
                     ClearDepthStencil is the command for a depth plane"
                        .into(),
                ));
            };
            let (resource, handle, home, view) = standalone_target(rec.device, texture)?;
            if convert::typeless_base(view.rhi_format()).is_some() {
                return Err(RhiError::BackendError(
                    "ClearColor names a depth texture: its view binds a DSV, \
                     not an RTV; ClearDepthStencil is the command for it"
                        .into(),
                ));
            }
            // One temporary RTV slot from the device's own CPU pool: the
            // clear needs a descriptor for the time of the call, and the
            // slot goes straight back after the clear.
            let slot = rec.device.heaps().alloc(DescriptorKind::Rtv, 1)?;
            let desc = D3D12Device::framebuffer_rtv_desc(&view, 0, 0)?;
            unsafe {
                rec.device.raw_device().CreateRenderTargetView(
                    view.resource(),
                    Some(&desc),
                    rec.device.heaps().cpu(DescriptorKind::Rtv, slot),
                );
            }
            // D3: a standalone clear leaves the resource where it found it.
            // COMMON was wrong for a back buffer (home PRESENT) and made the
            // next list's StateBefore wrong. D4: the slot is not rewound here
            // (the descriptor is read when the GPU executes the list); it is
            // handed to the caller and freed after the submit.
            rec.go(&resource, handle, home, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let rects = clear_rects(rects);
            unsafe {
                rec.list.ClearRenderTargetView(
                    rec.device.heaps().cpu(DescriptorKind::Rtv, slot),
                    &[*r, *g, *b, *a],
                    rects.as_deref(),
                );
            }
            rec.go(&resource, handle, home, home);
            rec.deferred_frees.push((DescriptorKind::Rtv, slot));
            Ok(())
        }

        Command::ClearDepthStencil {
            texture,
            depth,
            stencil,
            rects,
        } => {
            let (resource, handle, home, view) = standalone_target(rec.device, texture)?;
            if convert::typeless_base(view.rhi_format()).is_none() {
                return Err(RhiError::BackendError(
                    "ClearDepthStencil names a colour texture: its view binds \
                     an RTV, not a DSV; ClearColor is the command for it"
                        .into(),
                ));
            }
            let slot = rec.device.heaps().alloc(DescriptorKind::Dsv, 1)?;
            let desc = D3D12Device::framebuffer_dsv_desc(&view, 0, 0)?;
            unsafe {
                rec.device.raw_device().CreateDepthStencilView(
                    view.resource(),
                    Some(&desc),
                    rec.device.heaps().cpu(DescriptorKind::Dsv, slot),
                );
            }
            let flags = if matches!(
                view.rhi_format(),
                crate::types::Format::D24_UNORM_S8_UINT | crate::types::Format::D32_SFLOAT_S8_UINT
            ) {
                D3D12_CLEAR_FLAGS(D3D12_CLEAR_FLAG_DEPTH.0 | D3D12_CLEAR_FLAG_STENCIL.0)
            } else {
                D3D12_CLEAR_FLAG_DEPTH
            };
            rec.go(&resource, handle, home, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            let rects = clear_rects(rects);
            unsafe {
                rec.list.ClearDepthStencilView(
                    rec.device.heaps().cpu(DescriptorKind::Dsv, slot),
                    flags,
                    *depth,
                    *stencil as u8,
                    rects.as_deref(),
                );
            }
            // D3/D4: back to the tracked home state; the DSV slot lives until
            // the list has executed (see the ClearColor arm).
            rec.go(&resource, handle, home, home);
            rec.deferred_frees.push((DescriptorKind::Dsv, slot));
            Ok(())
        }

        // ---------- the M4 compute path (Баг№708) ----------
        Command::BindComputePipeline(pipeline) => {
            let gpu = pipeline.backend().ok_or_else(|| {
                RhiError::BackendError("the compute pipeline has no GPU backing".into())
            })?;
            let entry = rec.device.compute_pipeline_entry(gpu.handle)?;
            unsafe {
                rec.list.SetComputeRootSignature(&entry.root_signature.0);
                rec.list.SetPipelineState(&entry.pso.0);
            }
            rec.compute_pipeline_bound = true;
            Ok(())
        }

        Command::BindComputeDescriptorSets {
            pipeline,
            first_set,
            sets,
        } => {
            let gpu = pipeline.backend().ok_or_else(|| {
                RhiError::BackendError(
                    "a compute descriptor set's pipeline has no GPU backing".into(),
                )
            })?;
            // Validated for the same reason the graphics path validates it:
            // the layout the table is read with belongs to the pipeline.
            let _ = rec.device.compute_pipeline_entry(gpu.handle)?;
            if !rec.heaps_set {
                let heaps = [
                    Some(rec.device.heaps().cbv_srv_uav_heap().clone()),
                    Some(rec.device.heaps().sampler_heap().clone()),
                ];
                unsafe { rec.list.SetDescriptorHeaps(&heaps) };
                rec.heaps_set = true;
            }
            for (offset, set) in sets.iter().enumerate() {
                let Some(set_gpu) = set.backend() else {
                    return Err(RhiError::BackendError(format!(
                        "compute descriptor set {} has no GPU backing",
                        *first_set + offset as u32
                    )));
                };
                let set_entry = rec.device.set_entry(set_gpu.handle)?;
                let parameter = *first_set + offset as u32;
                if let Some(base) = set_entry.block_base() {
                    let gpu = rec.device.heaps().gpu(DescriptorKind::CbvSrvUav, base)?;
                    unsafe { rec.list.SetComputeRootDescriptorTable(parameter, gpu) };
                } else if let Some(base) = set_entry.sampler_block_base() {
                    let gpu = rec.device.heaps().gpu(DescriptorKind::Sampler, base)?;
                    unsafe { rec.list.SetComputeRootDescriptorTable(parameter, gpu) };
                }
            }
            Ok(())
        }

        Command::Dispatch { x, y, z } => {
            if !rec.compute_pipeline_bound {
                return Err(RhiError::BackendError(
                    "a compute dispatch needs a bound compute pipeline".into(),
                ));
            }
            unsafe { rec.list.Dispatch(*x, *y, *z) };
            Ok(())
        }

        Command::NextSubpass => Err(RhiError::NotSupported(
            "this backend supports single-subpass render passes; NextSubpass \
             has no subpass to step into"
                .into(),
        )),

        // ---------- the M2 surface ----------
        Command::CopyBuffer { src, dst, regions } => {
            let src_gpu = src.backend().ok_or_else(|| {
                RhiError::BackendError("copy source buffer has no GPU backing".into())
            })?;
            let dst_gpu = dst.backend().ok_or_else(|| {
                RhiError::BackendError("copy destination buffer has no GPU backing".into())
            })?;
            let device = rec.device;
            let src_entry = device.buffer_entry(src_gpu.handle)?;
            let dst_entry = device.buffer_entry(dst_gpu.handle)?;
            for region in regions {
                check_range(
                    region.src_offset,
                    region.size,
                    src_entry.size(),
                    "copy source",
                )?;
                check_range(
                    region.dst_offset,
                    region.size,
                    dst_entry.size(),
                    "copy destination",
                )?;
            }
            let src_res = src_entry.resource().clone();
            let dst_res = dst_entry.resource().clone();
            let src_handle = src_gpu.handle;
            let dst_handle = dst_gpu.handle;
            let src_home = src_entry.home_state();
            let dst_home = dst_entry.home_state();

            rec.go(
                &src_res,
                src_handle,
                src_home,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            rec.go(
                &dst_res,
                dst_handle,
                dst_home,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            for region in regions {
                if region.size == 0 {
                    continue;
                }
                unsafe {
                    // Destination first: among the D3D12 copies
                    // `CopyBufferRegion` names the destination before the
                    // source (the noted exception, BUGS №729), in both the
                    // SDK order and the windows 0.61 bindings.
                    rec.list.CopyBufferRegion(
                        &dst_res,
                        region.dst_offset,
                        &src_res,
                        region.src_offset,
                        region.size,
                    );
                }
            }
            rec.go(&src_res, src_handle, src_home, D3D12_RESOURCE_STATE_COMMON);
            rec.go(&dst_res, dst_handle, dst_home, D3D12_RESOURCE_STATE_COMMON);
            Ok(())
        }

        Command::CopyBufferToTexture { src, dst, regions } => {
            let src_gpu = src.backend().ok_or_else(|| {
                RhiError::BackendError("upload source buffer has no GPU backing".into())
            })?;
            let dst_gpu = dst.backend().ok_or_else(|| {
                RhiError::BackendError("upload destination texture has no GPU backing".into())
            })?;
            let device = rec.device;
            let src_entry = device.buffer_entry(src_gpu.handle)?;
            let dst_entry = device.texture_entry(dst_gpu.handle)?;
            let desc: TextureDesc = dst_entry.desc().clone();
            if !matches!(
                desc.dimensions,
                TextureDimensions::D1 | TextureDimensions::D2
            ) {
                return Err(RhiError::NotSupported(
                    "a recorded CopyBufferToTexture covers 1D and 2D textures; \
                     3D and cube uploads need subresource handling the RHI copy \
                     region cannot name yet"
                        .into(),
                ));
            }
            if dst.is_multisampled() {
                return Err(RhiError::NotSupported(
                    "multisampled textures have no direct upload path in D3D12; \
                     uploads go through a resolve"
                        .into(),
                ));
            }
            if regions.is_empty() {
                return Ok(());
            }

            let dxgi = convert::dxgi_format(desc.format).ok_or_else(|| {
                RhiError::BackendError(format!("no D3D12 format for {:?}", desc.format))
            })?;
            let dst_res = dst_entry.resource().clone();
            let src_res = src_entry.resource().clone();
            let dst_handle = dst_gpu.handle;
            let dst_home = dst_entry.home_state();
            rec.go(
                &dst_res,
                dst_handle,
                dst_home,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );

            for region in regions {
                let layer_count = if region.image_subresource.layer_count == 0 {
                    1
                } else {
                    region.image_subresource.layer_count
                };
                if layer_count != 1 {
                    return Err(RhiError::NotSupported(
                        "recorded CopyBufferToTexture currently supports layer_count==1; \
                         use upload_texture or split into per-layer regions"
                            .into(),
                    ));
                }

                // All-zero means "the destination mip's extent", not mip 0's:
                // a copy into mip 3 of a 64-wide texture covers 8 texels, and
                // using mip 0 both overstates the required size and writes past
                // the subresource.
                let extent = if region.image_extent.width == 0
                    && region.image_extent.height == 0
                    && region.image_extent.depth == 0
                {
                    let (w, h, d) = dst.mip_size(region.image_subresource.mip_level);
                    crate::types::Extent3D {
                        width: w.max(1),
                        height: h.max(1),
                        depth: d.max(1),
                    }
                } else {
                    region.image_extent
                };
                let copy_w = extent.width.max(1);
                let copy_h = match desc.dimensions {
                    TextureDimensions::D1 => 1,
                    _ => extent.height.max(1),
                };
                let copy_d = extent.depth.max(1);

                let tight = convert::row_pitch(desc.format, copy_w);
                let row_pitch = if region.buffer_row_length == 0 {
                    tight
                } else {
                    if crate::pipeline::is_compressed_format(desc.format) {
                        return Err(RhiError::NotSupported(
                            "recorded CopyBufferToTexture with buffer_row_length is not supported for compressed formats"
                                .into(),
                        ));
                    }
                    (region.buffer_row_length as u64)
                        .saturating_mul(crate::pipeline::format_size(desc.format) as u64)
                        .min(u32::MAX as u64) as u32
                };
                if !row_pitch.is_multiple_of(256) {
                    return Err(RhiError::NotSupported(format!(
                        "a recorded CopyBufferToTexture demands 256-byte row pitch, \
                         got {} bytes for {:?} (buffer_row_length={}, width={}); use \
                         upload_texture, which stages rows itself",
                        row_pitch, desc.format, region.buffer_row_length, copy_w
                    )));
                }
                if !region.buffer_offset.is_multiple_of(256) {
                    return Err(RhiError::NotSupported(format!(
                        "a recorded CopyBufferToTexture demands a 256-aligned buffer offset, \
                         saw {} (use upload_texture for misaligned staging)",
                        region.buffer_offset
                    )));
                }

                let rows = if region.buffer_image_height == 0 {
                    copy_h
                } else {
                    region.buffer_image_height.max(copy_h)
                };
                let required = (rows as u64)
                    .saturating_mul(row_pitch as u64)
                    .saturating_mul(copy_d as u64);
                if region.size != 0 && region.size < required {
                    return Err(RhiError::BackendError(format!(
                        "CopyBufferToTexture region size {} is smaller than required {} bytes",
                        region.size, required
                    )));
                }
                check_range(
                    region.buffer_offset,
                    required,
                    src_entry.size(),
                    "upload source buffer",
                )?;

                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: region.buffer_offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: dxgi,
                        Width: copy_w,
                        Height: copy_h,
                        Depth: copy_d,
                        RowPitch: row_pitch,
                    },
                };
                let src_box = D3D12_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: copy_w,
                    bottom: copy_h,
                    back: copy_d,
                };
                let src_view = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(src_res.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: footprint,
                    },
                };
                let dst_view = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(dst_res.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: D3D12Device::subresource_index(
                            &desc,
                            region.image_subresource.mip_level,
                            region.image_subresource.base_array_layer,
                        ),
                    },
                };
                unsafe {
                    rec.list.CopyTextureRegion(
                        &dst_view,
                        region.image_offset.x.max(0) as u32,
                        region.image_offset.y.max(0) as u32,
                        region.image_offset.z.max(0) as u32,
                        &src_view,
                        Some(&src_box),
                    )
                };
                // The API keeps nothing; the cloned COM references inside the
                // two locations are ours and must be released.
                for mut view in [src_view, dst_view] {
                    // SAFETY: the view is not used again after the copy.
                    drop(unsafe { std::mem::ManuallyDrop::take(&mut view.pResource) });
                }
            }
            rec.go(&dst_res, dst_handle, dst_home, D3D12_RESOURCE_STATE_COMMON);
            Ok(())
        }

        Command::PipelineBarrier(barrier) => {
            let memory_barriers = &barrier.memory_barriers;
            let buffer_barriers = &barrier.buffer_barriers;
            let texture_barriers = &barrier.texture_barriers;
            // Buffer and texture barriers map to per-resource transition
            // barriers. The command-level stage pair stays in the RHI's own
            // voids: a D3D12 transition barrier is scoped to the resource,
            // and the barriers' access pairs already name the uses the
            // stages would describe.
            for barrier in buffer_barriers {
                if barrier.is_ownership_transfer() {
                    return Err(RhiError::NotSupported(format!(
                        "buffer barrier ownership transfer (src_queue_family_index={}, dst_queue_family_index={}) is not supported by D3D12 recorder; use queue-agnostic barriers or a Vulkan multi-queue path",
                        barrier.src_queue_family_index, barrier.dst_queue_family_index
                    )));
                }
                let gpu = barrier.buffer.backend().ok_or_else(|| {
                    RhiError::BackendError("barrier buffer has no GPU backing".into())
                })?;
                let entry = rec.device.buffer_entry(gpu.handle)?;
                let res = entry.resource().clone();
                let home = entry.home_state();
                let after = convert::buffer_state(barrier.dst_access);
                rec.go(&res, gpu.handle, home, after);
            }
            for barrier in texture_barriers {
                // Bug №229: cheap layout/usage validation before emitting barrier.
                barrier.validate()?;
                if barrier.is_ownership_transfer() {
                    return Err(RhiError::NotSupported(format!(
                        "texture barrier ownership transfer (src_queue_family_index={}, dst_queue_family_index={}) is not supported by D3D12 recorder; use queue-agnostic barriers or a Vulkan multi-queue path",
                        barrier.src_queue_family_index, barrier.dst_queue_family_index
                    )));
                }
                let gpu = barrier.texture.backend().ok_or_else(|| {
                    RhiError::BackendError("barrier texture has no GPU backing".into())
                })?;
                let entry = rec.device.texture_entry(gpu.handle)?;
                let desc = entry.desc().clone();
                let (subresources, total_subresources) =
                    texture_barrier_subresources(&desc, &barrier.subresource_range);
                let res = entry.resource().clone();
                let home = entry.home_state();
                let after = convert::texture_state(barrier.new_layout);
                rec.go_subresources(
                    &res,
                    gpu.handle,
                    home,
                    after,
                    &subresources,
                    total_subresources,
                );
            }
            // Memory barriers have no per-resource D3D12 twin. When the
            // barrier names unordered access — a UAV write to make visible,
            // or a read of one — the D3D12 answer is the one global UAV
            // barrier, covering every unordered access the list made so far.
            // Barriers without UAV traffic ride the list's program order and
            // the transitions recorded above.
            if memory_barriers.iter().any(|b| {
                (b.src_access | b.dst_access)
                    .intersects(AccessFlags::SHADER_WRITE | AccessFlags::SHADER_READ)
            }) {
                rec.uav_barrier();
            }
            Ok(())
        }

        Command::SetViewport(viewport) => {
            let vp = D3D12_VIEWPORT {
                TopLeftX: viewport.x,
                TopLeftY: viewport.y,
                Width: viewport.width,
                Height: viewport.height,
                MinDepth: viewport.min_depth,
                MaxDepth: viewport.max_depth,
            };
            unsafe { rec.list.RSSetViewports(&[vp]) };
            Ok(())
        }

        Command::SetScissor(scissor) => {
            let rect = RECT {
                left: scissor.offset.x,
                top: scissor.offset.y,
                right: scissor.offset.x.saturating_add(scissor.extent.width as i32),
                bottom: scissor
                    .offset
                    .y
                    .saturating_add(scissor.extent.height as i32),
            };
            unsafe { rec.list.RSSetScissorRects(&[rect]) };
            Ok(())
        }

        // ---------- never supported by this backend ----------
        Command::DispatchRays { .. } => Err(RhiError::NotSupported(
            "ray tracing dispatch has no D3D12 path: the backend never created \
             a ray tracing pipeline state or shader table"
                .into(),
        )),
        Command::BuildAccelerationStructure(_info) => Err(RhiError::NotSupported(
            "BuildAccelerationStructure has no D3D12 path: BLAS/TLAS construction \
             is not implemented in the backend"
                .into(),
        )),
        Command::BeginDebugLabel { label, .. } => {
            // No marker sink is wired into this recorder; silently swallowing
            // a capture marker hides it from the capture, which is the only
            // thing it exists for.
            Err(RhiError::NotSupported(format!(
                "debug label {label:?} cannot be recorded: the D3D12 recorder \
                 carries no marker sink"
            )))
        }
        Command::EndDebugLabel => Err(RhiError::NotSupported(
            "EndDebugLabel cannot be recorded for the same reason as BeginDebugLabel".into(),
        )),
    }
}

/// One attachment clear the begin decoded: a D3D12 clear names a
/// descriptor, not an attachment, so the positional values turn into
/// whole-target clear facts before anything is recorded.
enum PassClear {
    Colour {
        slot: usize,
        colour: [f32; 4],
    },
    Depth {
        slot: usize,
        depth: f32,
        stencil: u32,
        stencil_plane: bool,
    },
}

/// Map a texture barrier subresource range to D3D12 subresource indices.
///
/// Returns `(subresources, total_subresources_for_resource)` so the recorder can
/// use `D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES` semantics when coverage is full.
/// Queue family indices are Vulkan-only ownership-transfer metadata and are
/// ignored by D3D12; callers should still validate barriers before recording.
fn texture_barrier_subresources(
    desc: &TextureDesc,
    range: &crate::sync::barrier::TextureSubresourceRange,
) -> (Vec<u32>, u32) {
    let mip_levels = desc.mip_levels.max(1);
    let array_layers = desc.array_layers.max(1);
    let resolved = range.resolved(mip_levels, array_layers);

    // D3D12 depth-stencil formats have plane 0 (depth) and plane 1 (stencil).
    let two_plane = matches!(
        desc.format,
        crate::types::Format::D24_UNORM_S8_UINT | crate::types::Format::D32_SFLOAT_S8_UINT
    );
    let plane_count: u32 = if two_plane { 2 } else { 1 };
    let total_subresources = mip_levels
        .saturating_mul(array_layers)
        .saturating_mul(plane_count);

    let mut planes: Vec<u32> = Vec::new();
    if two_plane {
        if range.aspects.contains(TextureAspectFlags::DEPTH) {
            planes.push(0);
        }
        if range.aspects.contains(TextureAspectFlags::STENCIL) {
            planes.push(1);
        }
        // Defensive: if caller selected an aspect set that maps to no planes
        // for this format, fall back to all format planes rather than emitting
        // no barrier.
        if planes.is_empty() {
            planes.push(0);
            planes.push(1);
        }
    } else {
        // Color, depth-only, or other single-plane formats.
        planes.push(0);
    }

    let mut subresources = Vec::with_capacity(
        (resolved.mip_level_count as usize)
            .saturating_mul(resolved.layer_count as usize)
            .saturating_mul(planes.len()),
    );
    for layer in resolved.base_array_layer..resolved.base_array_layer + resolved.layer_count {
        for mip in resolved.base_mip_level..resolved.base_mip_level + resolved.mip_level_count {
            for &plane in &planes {
                subresources.push(D3D12Device::subresource_index_with_plane(
                    desc, mip, layer, plane,
                ));
            }
        }
    }

    (subresources, total_subresources)
}

/// A range is refused before any part of it is recorded: offset shall lie at
/// or before the limit, and offset + size shall not overtake the end of it.
fn check_range(offset: u64, size: u64, limit: u64, what: &str) -> RhiResult<()> {
    let end = offset.saturating_add(size);
    if end > limit {
        return Err(RhiError::BackendError(format!(
            "the {what} range {offset}..{end} overflows a {limit}-byte resource"
        )));
    }
    Ok(())
}

/// The tracked texture behind a render target: the resource to move, its
/// tracked handle, and the home state the transit leaves from. A
/// heap-pinned home is refused here — a pinned state cannot become a
/// render target either, and emitting a transition for it would only hand
/// the runtime a rejection (the №744 lesson).
fn target_of(
    device: &D3D12Device,
    handle: u64,
) -> RhiResult<(ID3D12Resource, u64, D3D12_RESOURCE_STATES)> {
    let entry = device.texture_entry(handle)?;
    let home = entry.home_state();
    if heap_stuck(home) {
        return Err(RhiError::NotSupported(format!(
            "a render target (texture {handle}) lives in a pinned heap \
             state ({home:?}) that cannot name a transition, let alone a \
             render-state one; the backend refuses instead of recording a \
             barrier the runtime would throw out"
        )));
    }
    Ok((entry.resource().clone(), handle, home))
}

/// The tracked texture behind a standalone clear's view, plus the view
/// itself (the descriptor factories take one): the same pinned-home
/// refusal. The colour/depth split belongs to the individual arms, where
/// the arrived command's demand is known and the mismatch can name it.
fn standalone_target(
    device: &D3D12Device,
    texture: &crate::resource::TextureView,
) -> RhiResult<(
    ID3D12Resource,
    u64,
    D3D12_RESOURCE_STATES,
    super::device::ViewEntry,
)> {
    let gpu = texture
        .backend()
        .ok_or_else(|| RhiError::BackendError("the clear target view has no GPU backing".into()))?;
    let view = device.view_entry(gpu.handle)?;
    let (resource, handle, home) = target_of(device, view.texture_handle())?;
    Ok((resource, handle, home, view))
}

/// The rects of a clear command as the D3D12 clear calls name them; an
/// empty list means the whole target, expressed as `None` — the API's way
/// of saying "no rect windows, clear everything".
fn clear_rects(rects: &[Rect2D]) -> Option<Vec<RECT>> {
    if rects.is_empty() {
        return None;
    }
    Some(
        rects
            .iter()
            .map(|rect| RECT {
                left: rect.offset.x,
                top: rect.offset.y,
                right: rect.offset.x.saturating_add(rect.extent.width as i32),
                bottom: rect.offset.y.saturating_add(rect.extent.height as i32),
            })
            .collect(),
    )
}

// `discriminant` lived here to name the command family in the M4 refusal
// message. The compute path is implemented now, so the refusal and its helper
// are gone.
