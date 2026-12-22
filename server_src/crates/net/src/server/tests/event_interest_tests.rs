use super::*;
use rfs_core::entity::PlayerPosture;
use rfs_core::math::{Transform, Vec3f};

const VIEWER: u32 = 1;
const VIEWER_SHIP: u64 = 10;
const VIEWER_PLAYER_ENTITY: u64 = 20;
const FAR_SHIP: u64 = 30;
const FAR_PLAYER_ENTITY: u64 = 40;
const BULKHEAD: u64 = 50;

fn ship(id: u64, x: f32) -> ShipEntity {
    ShipEntity {
        entity_id: EntityId::new(id),
        ship_class_id: 0,
        transform: Transform::from_position(Vec3f::new(x, 0.0, 0.0)),
        position_exact: rfs_core::world_position::WorldPosition::from_vec3(Vec3f::new(x, 0.0, 0.0)),
        velocity: Vec3f::ZERO,
        angular_velocity: Vec3f::ZERO,
        health: 100.0,
        max_health: 100.0,
        flags: EntityFlags::empty(),
        fuel: 50.0,
        max_fuel: 50.0,
        speed: 0.0,
        max_speed: 10.0,
        heading: 0.0,
        rudder_angle: 0.0,
        throttle: 0.0,
        half_size: Vec3f::new(50.0, 30.0, 150.0),
        last_hit: None,
        compartments: Vec::new(),
        stations: Vec::new(),
        team: 0,
    }
}

fn player(entity_id: u64, player_id: u32, ship_id: u64, name: &str) -> PlayerEntity {
    PlayerEntity {
        entity_id: EntityId::new(entity_id),
        player_id,
        name: name.to_string(),
        team: 0,
        transform: Transform::from_position(Vec3f::new(0.0, 0.0, 0.0)),
        velocity: Vec3f::ZERO,
        posture: PlayerPosture::Standing,
        health: 100.0,
        max_health: 100.0,
        stamina: 100.0,
        max_stamina: 100.0,
        current_station: None,
        current_ship: Some(EntityId::new(ship_id)),
        input_sequence: 0,
        last_acknowledged_tick: 0,
    }
}

/// The viewer at the origin on its own ship, plus a second hull and crewman
/// parked far beyond `ship_radius` (5000 by default), so anything about them
/// is invisible by construction.
fn world() -> InterestManager {
    let mgr = InterestManager::new(InterestConfig::default());
    mgr.add_ship(ship(VIEWER_SHIP, 0.0));
    mgr.add_player(
        player(VIEWER_PLAYER_ENTITY, VIEWER, VIEWER_SHIP, "viewer"),
        EntityId::new(VIEWER_SHIP),
    );
    mgr.add_ship(ship(FAR_SHIP, 20_000.0));
    mgr.add_player(
        player(FAR_PLAYER_ENTITY, 2, FAR_SHIP, "far"),
        EntityId::new(FAR_SHIP),
    );
    mgr.compute_interest(VIEWER);
    mgr
}

fn ship_sunk(ship_id: u64) -> GameEvent {
    GameEvent::ShipSunk {
        ship: EntityId::new(ship_id),
        position: Vec3f::ZERO,
    }
}

/// Every variant has to name the entity it happened to, or the filter has
/// nothing to filter on and the leak comes straight back. The two global
/// variants name none — they cannot be filtered, and they are not meant to
/// be.
#[test]
fn every_event_variant_names_its_subject() {
    let id = EntityId::new(1);
    let empty = |e: GameEvent| NetServer::event_subjects(&e).is_empty();

    assert!(empty(GameEvent::TeamScoreChanged { team: 0, score: 1 }));
    assert!(empty(GameEvent::MatchStateChanged {
        state: MatchState::Waiting
    }));
    // Stage 2: the operator's announcement names no entity, deliberately —
    // filtering it would mean dropping the text for viewers whose interest
    // does not cover the whole match, and the words have no subject.
    assert!(empty(GameEvent::Announcement {
        text: "test".into()
    }));

    let named = [
        GameEvent::ShipHit {
            target: id,
            projectile: id,
            position: Vec3f::ZERO,
            normal: Vec3f::ZERO,
            damage: 1.0,
            penetration: 1.0,
            hit_compartment: None,
        },
        ship_sunk(1),
        // Bug №701: the manifest pin must not rot when a variant smells
        // future — a subjectless variant would mirror the no-leak test
        // here.
        GameEvent::ShipSinkingStarted { ship: id },
        GameEvent::CompartmentFlooded {
            compartment: id,
            water_level: 1.0,
        },
        GameEvent::CompartmentSealed { compartment: id },
        GameEvent::CompartmentBreached { compartment: id },
        GameEvent::StationOccupied {
            station: id,
            player: id,
        },
        GameEvent::StationVacated {
            station: id,
            player: id,
        },
        GameEvent::PlayerSpawned {
            player: id,
            ship: id,
            position: Vec3f::ZERO,
        },
        GameEvent::PlayerDied {
            player: id,
            killer: None,
        },
        GameEvent::ProjectileFired {
            projectile: id,
            position: Vec3f::ZERO,
            velocity: Vec3f::ZERO,
            weapon: id,
        },
        GameEvent::ProjectileImpact {
            projectile: id,
            position: Vec3f::ZERO,
            normal: Vec3f::ZERO,
        },
        GameEvent::BulkheadStateChanged {
            bulkhead: id,
            is_sealed: true,
        },
        GameEvent::PumpStateChanged {
            pump: id,
            is_active: true,
        },
        GameEvent::FireStarted {
            compartment: id,
            intensity: 1.0,
        },
        GameEvent::FireExtinguished { compartment: id },
    ];
    for event in named {
        assert!(
            !NetServer::event_subjects(&event).is_empty(),
            "{event:?} named no subject, so it could never be filtered"
        );
    }
}

/// The defect itself: a hull the client's snapshot does not contain must not
/// be described by its events. Before №635 this reached the viewer.
#[test]
fn an_event_about_a_ship_outside_the_viewer_interest_is_not_sent() {
    let mgr = world();
    assert!(
        !mgr.should_replicate_entity(VIEWER, EntityId::new(FAR_SHIP)),
        "the fixture is not actually invisible, so this proves nothing"
    );
    assert!(
        !NetServer::event_reaches(&mgr, VIEWER, &ship_sunk(FAR_SHIP)),
        "a ship beyond interest leaked to the viewer through its events"
    );
}

/// The other half: the same event about a hull the viewer can see still
/// arrives. Without this the filter could be made to pass by dropping
/// everything.
#[test]
fn an_event_about_a_ship_the_viewer_can_see_is_sent() {
    let mgr = world();
    assert!(
        mgr.should_replicate_entity(VIEWER, EntityId::new(VIEWER_SHIP)),
        "the fixture's own ship is not visible, so this proves nothing"
    );
    assert!(
        NetServer::event_reaches(&mgr, VIEWER, &ship_sunk(VIEWER_SHIP)),
        "an event about a visible ship was dropped"
    );
}

/// Bug №634: chat is routed by its channel, not by the entity in it.
/// `All` names no subject — everyone on the server is in the chat. A
/// narrower channel is about the sender: the crew that can see the
/// player hears them, interest decides; a far player's narrow chat must
/// not reach a viewer who cannot see them. (The command path refuses
/// Team/Whisper outright, so Ship is the only narrow channel that
/// reaches the wire as an event.)
#[test]
fn chat_events_are_routed_by_their_channel() {
    let mgr = world();
    let author = EntityId::new(VIEWER_PLAYER_ENTITY);
    let all_chat = GameEvent::ChatReceived {
        player: author,
        message: "hello all".into(),
        channel: ChatChannel::All,
    };
    let ship_chat = GameEvent::ChatReceived {
        player: author,
        message: "hello ship".into(),
        channel: ChatChannel::Ship,
    };
    let far_chat = GameEvent::ChatReceived {
        player: EntityId::new(FAR_PLAYER_ENTITY),
        message: "hello ship".into(),
        channel: ChatChannel::Ship,
    };

    assert!(
        NetServer::event_subjects(&all_chat).is_empty(),
        "all-chat named a subject, so interest would filter what cannot be filtered"
    );
    assert!(
        NetServer::event_subjects(&ship_chat).contains(&author),
        "ship-chat named no subject, so it would broadcast to the whole server"
    );
    assert!(
        NetServer::event_reaches(&mgr, VIEWER, &all_chat),
        "a viewer must receive all-chat"
    );
    assert!(
        NetServer::event_reaches(&mgr, VIEWER, &ship_chat),
        "a crewmate must receive the ship channel of a player they can see"
    );
    assert!(
        !NetServer::event_reaches(&mgr, VIEWER, &far_chat),
        "a far player's narrow chat leaked through the event path"
    );
}

/// Stage 2 (`say`): the announcement reaches every viewer wherever their
/// interest sits — the words have no subject to filter on, so a viewer
/// whose snapshot shares nothing with the event still gets them (the
/// same rule all-chat reads).
#[test]
fn an_announcement_reaches_every_viewer_wherever_their_interest_sits() {
    let mgr = world();
    assert!(
        !mgr.should_replicate_entity(VIEWER, EntityId::new(FAR_SHIP)),
        "the fixture is not actually invisible, so this proves nothing"
    );
    let announcement = GameEvent::Announcement {
        text: "server stops in 10 s".into(),
    };
    assert!(
        NetServer::event_subjects(&announcement).is_empty(),
        "the announcement named a subject, so its fan-out would be filtered"
    );
    assert!(
        NetServer::event_reaches(&mgr, VIEWER, &announcement),
        "an operator's announcement was dropped on a viewer without overlapping interest"
    );
}

/// `entity_layers` never holds bulkheads or pumps. They reach a viewer only
/// after the emitter registers the hull they hang off — the explicit rule
/// that replaces the old "untracked means visible" broadcast.
#[test]
fn a_registered_bulkhead_inherits_its_owners_interest() {
    let mgr = world();
    mgr.register_subject_owner(EntityId::new(BULKHEAD), EntityId::new(VIEWER_SHIP));
    let event = GameEvent::BulkheadStateChanged {
        bulkhead: EntityId::new(BULKHEAD),
        is_sealed: true,
    };
    assert!(
        NetServer::event_reaches(&mgr, VIEWER, &event),
        "a registered bulkhead on a visible hull was silently dropped"
    );
}

/// The defect itself: an id nobody registered used to reach every viewer,
/// because `should_replicate_subject` treated "unknown" as "visible".
#[test]
fn an_unregistered_subject_is_not_reported_as_visible() {
    let mgr = world();
    assert!(
        !mgr.should_replicate_subject(VIEWER, EntityId::new(BULKHEAD)),
        "an id the manager has never seen was treated as visible"
    );
    let event = GameEvent::PumpStateChanged {
        pump: EntityId::new(BULKHEAD),
        is_active: true,
    };
    assert!(
        !NetServer::event_reaches(&mgr, VIEWER, &event),
        "an unregistered pump reached a viewer"
    );
    assert!(
        !mgr.should_replicate_subject(VIEWER, EntityId::new(FAR_SHIP)),
        "a tracked ship outside interest was treated as visible"
    );
}

/// One visible subject is enough. A player who can see the hull that was
/// hit needs the hit even when the shell has already flown out of range.
#[test]
fn one_visible_subject_is_enough() {
    let mgr = world();
    let event = GameEvent::PlayerSpawned {
        // Own crewman (visible) aboard a hull nobody can see.
        player: EntityId::new(VIEWER_PLAYER_ENTITY),
        ship: EntityId::new(FAR_SHIP),
        position: Vec3f::ZERO,
    };
    assert!(
        NetServer::event_reaches(&mgr, VIEWER, &event),
        "an event was dropped although one of its subjects was visible"
    );

    // Neither subject visible ⇒ dropped.
    let event = GameEvent::PlayerSpawned {
        player: EntityId::new(FAR_PLAYER_ENTITY),
        ship: EntityId::new(FAR_SHIP),
        position: Vec3f::ZERO,
    };
    assert!(
        !NetServer::event_reaches(&mgr, VIEWER, &event),
        "an event about two invisible subjects reached the viewer"
    );
}

/// Match and team state name no entity and go to everyone who has a world.
#[test]
fn an_event_with_no_subject_reaches_a_tracked_viewer() {
    let mgr = world();
    let event = GameEvent::MatchStateChanged {
        state: MatchState::Starting,
    };
    assert!(NetServer::event_reaches(&mgr, VIEWER, &event));
    assert!(NetServer::event_reaches(
        &mgr,
        VIEWER,
        &GameEvent::TeamScoreChanged { team: 0, score: 3 }
    ));
}

/// A connection the game layer has not registered yet has no world, and
/// Bug №164 already holds its first full state back for that reason. Events
/// follow the same rule instead of describing a world it has not been given.
#[test]
fn a_viewer_the_game_layer_has_not_registered_yet_hears_nothing() {
    let mgr = world();
    let unregistered = 99;
    assert!(!mgr.has_player(unregistered));
    assert!(!NetServer::event_reaches(
        &mgr,
        unregistered,
        &ship_sunk(VIEWER_SHIP)
    ));
    assert!(
        !NetServer::event_reaches(
            &mgr,
            unregistered,
            &GameEvent::MatchStateChanged {
                state: MatchState::Starting,
            }
        ),
        "an untracked viewer was handed a match event"
    );
}
