use super::*;
use std::sync::atomic::Ordering;

// ---------- Bug №1065: the per-layer merge base and reordered deltas ----------

fn next_seq(seq: &AtomicU64) -> u32 {
    seq.fetch_add(1, Ordering::Relaxed) as u32
}

fn craft_entity_of(id: u64, entity_type: EntityType) -> EntityState {
    let mut entity = craft_entity(id);
    entity.entity_type = entity_type;
    entity
}

#[allow(clippy::too_many_arguments)]
fn craft_delta(
    layer: u8,
    base_tick: u32,
    server_tick: u32,
    created: Vec<EntityState>,
    updated: Vec<EntityStateUpdate>,
    is_resync: bool,
) -> StateDeltaPacket {
    StateDeltaPacket {
        layer,
        base_tick,
        server_tick,
        server_time: server_tick as f64 / 30.0,
        is_resync,
        created,
        updated,
        destroyed: Vec::new(),
        projectile_created: Vec::new(),
        projectile_updated: Vec::new(),
        projectile_destroyed: Vec::new(),
    }
}

fn health_update(id: u64, health: f32) -> EntityStateUpdate {
    EntityStateUpdate {
        entity_id: EntityId(id),
        transform: None,
        velocity: None,
        angular_velocity: None,
        health: Some(health),
        flags: None,
        ship_data: None,
        station_data: None,
        player_data: None,
    }
}

/// Accepts the handshake and seeds tick 100 with one ship, so every layer's
/// applied clock starts from the same base.
async fn accept_and_seed(
    client: &NetClient,
    server: &UdpSocket,
    client_addr: SocketAddr,
    seq: &AtomicU64,
    rx: &mut mpsc::Receiver<ClientEvent>,
    session: u128,
) {
    let accept = ConnectAcceptPacket {
        server_tick: 100,
        server_time: 100.0 / 30.0,
        assigned_client_id: 5,
        match_id: Uuid::new_v4(),
        tick_rate: 30,
        session,
    };
    send_to(
        server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(seq),
            &accept,
        ),
    )
    .await;
    wait_for(rx, client, "Connected", is_connected).await;

    send_to(
        server,
        client_addr,
        &craft(
            PacketType::StateFull,
            ChannelType::Unreliable,
            next_seq(seq),
            &craft_full_state(100, &[1]),
        ),
    )
    .await;
    wait_until("full state 100 applied", || {
        client.applied_layer_ticks().iter().all(|&t| t == 100)
    })
    .await;
}

/// Bug №1065: a delta that overtakes its predecessor is a reorder, not a
/// base mismatch. It must be held and then applied on top of the chain, or
/// the layer stalls and the update it carries is lost for good.
#[tokio::test]
async fn a_reordered_delta_chain_is_held_and_then_applied_in_order() {
    let (client, server, mut rx, client_addr) = crafted_session().await;
    let seq = Arc::new(AtomicU64::new(2));
    accept_and_seed(&client, &server, client_addr, &seq, &mut rx, 91).await;

    // D2 (base 102) overtakes D1 (base 100) on the unreliable channel.
    let d2 = craft_delta(0, 102, 104, Vec::new(), vec![health_update(2, 42.0)], false);
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &d2,
        ),
    )
    .await;
    wait_until("the future-base delta is held", || {
        client.pending_deltas.lock().held(0) == 1
    })
    .await;

    let d1 = craft_delta(0, 100, 102, vec![craft_entity(2)], Vec::new(), false);
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &d1,
        ),
    )
    .await;

    wait_until("the reordered chain drained", || {
        client.applied_layer_ticks()[0] == 104
    })
    .await;
    assert_eq!(
        client.base_mismatch_drops(),
        0,
        "a reorder must not be counted as a lost base"
    );
    assert_eq!(client.pending_deltas.lock().held(0), 0);
    let states = client.entity_states.read();
    assert_eq!(
        states.get(&EntityId(2)).expect("D1 created it").health,
        42.0,
        "D2's update must land on the entity D1 created"
    );
}

/// Bug №1065: layers publish at different rates, so a layer's apply can
/// target a lower tick than another layer's. The next delta of that layer
/// must merge onto the last apply, not onto the ring's max tick, or its
/// update silently disappears while the applied clock says it landed.
#[tokio::test]
async fn a_layer_delta_below_another_layers_tick_still_becomes_the_merge_base() {
    let (client, server, mut rx, client_addr) = crafted_session().await;
    let seq = Arc::new(AtomicU64::new(2));
    accept_and_seed(&client, &server, client_addr, &seq, &mut rx, 92).await;

    // Another layer jumps to 105 first.
    let ahead = craft_delta(
        1,
        100,
        105,
        vec![craft_entity_of(10, EntityType::Compartment)],
        Vec::new(),
        false,
    );
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &ahead,
        ),
    )
    .await;
    wait_until("layer 1 reached 105", || {
        client.applied_layer_ticks()[1] == 105
    })
    .await;

    // Layer 0 applies 101 (a tick BELOW the ring's newest, 105), then 102.
    let first = craft_delta(0, 100, 101, vec![craft_entity(2)], Vec::new(), false);
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &first,
        ),
    )
    .await;
    wait_until("layer 0 reached 101", || {
        client.applied_layer_ticks()[0] == 101
    })
    .await;

    let second = craft_delta(0, 101, 102, Vec::new(), vec![health_update(2, 42.0)], false);
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &second,
        ),
    )
    .await;
    wait_until("layer 0 reached 102", || {
        client.applied_layer_ticks()[0] == 102
    })
    .await;

    let states = client.entity_states.read();
    assert_eq!(
        states.get(&EntityId(2)).expect("created at 101").health,
        42.0,
        "the 102 update must merge onto the 101 result, not the max-tick snapshot"
    );
    assert_eq!(client.base_mismatch_drops(), 0);
}

/// The server legally builds layer deltas up to MAX_ENTITIES_PER_SNAPSHOT
/// entities and cuts them at MAX_REASSEMBLED_SIZE. The client used to parse
/// them with the 1 MiB wire cap, so a large resync was discarded before it
/// could move the base: the layer never healed.
#[tokio::test]
async fn a_resync_delta_above_one_mib_is_parsed_and_applied() {
    let (client, _server, _rx, _addr) = crafted_session().await;

    const ENTITIES: usize = 128;
    const NAME_LEN: usize = 9_000;
    let created: Vec<EntityState> = (0..ENTITIES)
        .map(|i| {
            let id = i as u64 + 1;
            let mut entity = craft_entity_of(id, EntityType::Player);
            entity.player_data = Some(PlayerStateData {
                player_id: id as u32,
                name: "x".repeat(NAME_LEN),
                team: 0,
                current_station: None,
                current_ship: None,
                posture: PlayerPosture::Standing,
                health: 100.0,
                stamina: 100.0,
            });
            entity
        })
        .collect();
    let delta = craft_delta(
        crate::snapshot::LAYER_PLAYER,
        0,
        1,
        created,
        Vec::new(),
        true,
    );
    let payload = rfs_core::packet::encode(&delta).expect("delta encodes");

    assert!(
        payload.len() as u64 > WIRE_LIMIT,
        "fixture must exceed the old 1 MiB cap, got {}",
        payload.len()
    );
    assert!(payload.len() as u64 <= REASSEMBLED_LIMIT);

    NetClient::process_state_packet(
        PacketType::StateDelta,
        &payload,
        &client.snapshot_buffer,
        &client.event_sender,
        &client.latest_state,
        &client.current_tick,
        &client.server_tick,
        &client.server_time,
        &client.entity_states,
        &client.projectile_states,
        &client.last_applied_layer,
        &client.applied_delta_count,
        &client.applied_delta_count_by_layer,
        &client.base_mismatch_drops,
        &client.base_mismatch_drops_by_layer,
        &client.stall_logged,
        &client.stale_delta_drops,
        &client.stale_full_state_drops,
        &client.resync_requests,
        &client.pending_deltas,
    )
    .expect("a legal reassembled delta must parse");

    assert_eq!(
        client.applied_layer_ticks()[crate::snapshot::LAYER_PLAYER as usize],
        1,
        "the resync base must move, or the layer never heals"
    );
}

/// Bug №1065: a genuinely lost delta cannot be reconstructed, but it must
/// not turn into a permanent drop loop either. The future chain is held,
/// a resync is requested, and the server's resync replaces the layer and
/// clears the obsolete chain.
#[tokio::test]
async fn a_lost_delta_leaves_the_chain_held_until_a_resync_replaces_the_layer() {
    let (client, server, mut rx, client_addr) = crafted_session().await;
    let seq = Arc::new(AtomicU64::new(2));
    accept_and_seed(&client, &server, client_addr, &seq, &mut rx, 93).await;

    // The delta with base 100 is lost; the next one (base 102) arrives.
    let d2 = craft_delta(0, 102, 104, vec![craft_entity(2)], Vec::new(), false);
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &d2,
        ),
    )
    .await;
    wait_until("the future-base delta is held", || {
        client.pending_deltas.lock().held(0) == 1
    })
    .await;
    wait_until("the stall asked for a resync", || {
        client.resync_requests_sent() >= 1
    })
    .await;

    // The server answers with a full layer replacement at 110.
    let resync = craft_delta(0, 104, 110, vec![craft_entity(3)], Vec::new(), true);
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateDelta,
            ChannelType::Unreliable,
            next_seq(&seq),
            &resync,
        ),
    )
    .await;
    wait_until("the resync applied", || {
        client.applied_layer_ticks()[0] == 110
    })
    .await;

    assert_eq!(
        client.pending_deltas.lock().held(0),
        0,
        "a resync supersedes the held chain"
    );
    let states = client.entity_states.read();
    assert!(
        states.contains_key(&EntityId(3)),
        "the resync's content must be applied"
    );
    assert!(
        !states.contains_key(&EntityId(2)),
        "the obsolete held delta must not be applied after the resync"
    );
}
