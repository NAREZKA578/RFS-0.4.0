//! Turning window events into application state changes: keyboard, mouse,
//! focus, modifiers and resizes.

use rfs_client::render::ui::{MenuInput, MenuModifiers, Screen};
use rfs_core::entity::EntityId;
use rfs_core::packet::ServerCommand;
use winit::event::{DeviceEvent, ElementState, Event, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopWindowTarget;
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

use rfs_client::render::game_loop::map_winit_key;

use super::commands::{send_chat_line, station_action_for_key};
use super::frame;
use super::menu::{apply_menu_command, key_to_menu_key};
use super::scene::release_camera_keys;
use super::state::{rebuild_controller_camera, App};

impl App {
    pub(crate) fn handle_event(
        &mut self,
        event: Event<()>,
        control_flow: &EventLoopWindowTarget<()>,
    ) {
        match event {
            // Raw mouse motion, not cursor position: the deltas stay
            // correct even when a confined cursor stops at a window edge,
            // and there is no re-centring feedback to make the view jerk.
            // Winit's default device-event filter is "when focused".
            Event::DeviceEvent {
                event: DeviceEvent::MouseMotion { delta },
                ..
            } => {
                let App {
                    controller,
                    menu_screen,
                    mouse_captured,
                    camera_lock,
                    ..
                } = self;
                if *mouse_captured && menu_screen.screen() == Screen::Playing && !*camera_lock {
                    controller.handle_mouse(delta.0 as f32, delta.1 as f32);
                }
            }
            Event::WindowEvent { event, .. } => window_event(self, event, control_flow),
            Event::AboutToWait => frame::about_to_wait(self, control_flow),
            _ => {}
        }
    }
}

fn window_event(app: &mut App, event: WindowEvent, control_flow: &EventLoopWindowTarget<()>) {
    match event {
        WindowEvent::CloseRequested => control_flow.exit(),
        WindowEvent::KeyboardInput { event, .. } => keyboard_input(app, event, control_flow),
        WindowEvent::MouseInput {
            button: MouseButton::Left,
            state,
            ..
        } => mouse_input(app, state, control_flow),
        // Fallback look for platforms that refuse the pointer
        // grab: successive cursor positions while the left button
        // is held (winit 0.29 has no button-held delta event).
        // When the grab works, raw `MouseMotion` above is used and
        // this path is skipped entirely.
        WindowEvent::CursorMoved { position, .. } => {
            cursor_moved(app, position.x, position.y, control_flow)
        }
        // The wheel scrolls the server table: line deltas come
        // as whole notches, pixel deltas (trackpads) as pixels —
        // one table row is 56 px, so both become the same line
        // count. winit reports wheel-up as positive; the screen
        // takes positive lines as "toward the end of the list".
        WindowEvent::MouseWheel { delta, .. } => mouse_wheel(app, delta, control_flow),
        // Alt-tabbing must give the desktop its pointer back, or
        // the user is left with an invisible, confined cursor.
        WindowEvent::Focused(false) => focus_lost(app),
        WindowEvent::ModifiersChanged(modifiers) => {
            // Carried across events: a key event does not carry its
            // own modifiers on this winit version.
            let state = modifiers.state();
            app.interface_modifiers = MenuModifiers {
                shift: state.contains(winit::keyboard::ModifiersState::SHIFT),
                control: state.contains(winit::keyboard::ModifiersState::CONTROL),
                alt: state.contains(winit::keyboard::ModifiersState::ALT),
            };
        }
        // Rebuilt lazily on the next frame: the swapchain cannot
        // be recreated from inside the resize event reliably.
        WindowEvent::Resized(size) => {
            // A minimised window reports 0x0. Asking the swapchain for that
            // (the old code clamped it to 1x1) is
            // VUID-VkSwapchainCreateInfoKHR-pNext-07781 when the surface
            // reports no extent, and it left the chain stuck at 1x1. The
            // surface is simply not ready: keep the last chain until a real
            // size comes back.
            if size.width == 0 || size.height == 0 {
                return;
            }
            if std::env::var_os("RFS_SWAPCHAIN_DEBUG").is_some() {
                eprintln!(
                    "[main] window resized event: {}x{}",
                    size.width, size.height
                );
            }
            rebuild_controller_camera(&mut app.controller, size.width, size.height);
            app.menu_screen
                .set_screen_size(size.width as f32, size.height as f32);
            app.renderer.resize(size.width, size.height);
        }
        // Going fullscreen changes the scale factor as well;
        // winit delivers that separately from `Resized`.
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
            let size = app.window.inner_size();
            // Same rule as Resized: 0x0 means the surface is not ready.
            if size.width == 0 || size.height == 0 {
                return;
            }
            if std::env::var_os("RFS_SWAPCHAIN_DEBUG").is_some() {
                eprintln!(
                    "[main] scale-factor-changed resize: {}x{}",
                    size.width, size.height
                );
            }
            rebuild_controller_camera(&mut app.controller, size.width, size.height);
            // The logical size changes even when the physical
            // extent does not; re-derive it before laying out.
            app.menu_screen.set_dpi_scale(scale_factor as f32);
            app.menu_screen
                .set_screen_size(size.width as f32, size.height as f32);
            app.renderer.resize(size.width, size.height);
        }
        _ => {}
    }
}

fn keyboard_input(
    app: &mut App,
    event: winit::event::KeyEvent,
    control_flow: &EventLoopWindowTarget<()>,
) {
    let App {
        rig,
        menu_screen,
        controller,
        net_bridge,
        world_view,
        renderer,
        map_is_land,
        pending_station_action,
        interface_modifiers,
        left_dragging,
        last_cursor,
        camera_lock,
        ..
    } = app;

    let pressed = matches!(event.state, ElementState::Pressed);
    // The map switch: available on every screen unless the
    // chat line owns the keyboard. One key, two demo maps.
    if pressed
        && !event.repeat
        && !menu_screen.chat_open()
        && event.physical_key == PhysicalKey::Code(KeyCode::KeyM)
    {
        *map_is_land = !*map_is_land;
        rfs_client::render::game_loop::switch_map(
            &mut rig.scene,
            rig.map_water_id,
            rig.map_land_id,
            *map_is_land,
        );
        println!(
            "[main] map: {}",
            if *map_is_land { "land" } else { "water" }
        );
    }
    if pressed && menu_screen.screen() == Screen::Playing {
        if menu_screen.chat_open() {
            // The chat line owns the keyboard while it is
            // open: Escape closes it (not the pause), Enter
            // sends, the rest is text.
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => menu_screen.close_chat(),
                Key::Named(NamedKey::Enter) => {
                    if let Some(line) = menu_screen.take_chat() {
                        send_chat_line(net_bridge.as_ref(), world_view.as_ref(), &line);
                    }
                }
                // Space arrives as a named key, not as text; without this the
                // chat could not contain a single space.
                Key::Named(NamedKey::Space) => menu_screen.push_chat(" "),
                Key::Character(text) => menu_screen.push_chat(text),
                key => {
                    // The chat line is the same editor as a text field:
                    // forward the keys it knows (Backspace, Delete, arrows,
                    // Home, End) through the menu's unified input instead of
                    // dropping them.
                    if let Some(code) = key_to_menu_key(key) {
                        let _ = menu_screen.handle(MenuInput::Key {
                            code,
                            modifiers: *interface_modifiers,
                        });
                    }
                }
            }
        } else if menu_screen.picker_open() {
            // The picker owns the arrows while it is open.
            let input = match event.logical_key {
                Key::Named(NamedKey::ArrowUp) => Some(MenuInput::Up),
                Key::Named(NamedKey::ArrowDown) => Some(MenuInput::Down),
                Key::Named(NamedKey::Enter) => Some(MenuInput::Activate),
                Key::Named(NamedKey::Escape) | Key::Named(NamedKey::Tab) => Some(MenuInput::Back),
                _ => None,
            };
            if let Some(input) = input {
                if let Some(command) = menu_screen.handle(input) {
                    apply_menu_command(command, rig, menu_screen, net_bridge, renderer);
                }
            }
        } else if event.logical_key == Key::Named(NamedKey::Escape) {
            menu_screen.open_pause();
            release_camera_keys(controller);
            *left_dragging = false;
            *last_cursor = None;
        } else if event.logical_key == Key::Named(NamedKey::Enter)
            && world_view
                .as_ref()
                .is_some_and(|view| view.our_player_needs_respawn())
        {
            // The server's own death test said yes: ask to
            // come back instead of sitting on a wreck.
            if let (Some(bridge), Some(player)) = (
                net_bridge.as_ref(),
                world_view
                    .as_ref()
                    .and_then(|view| view.our_player_entity()),
            ) {
                bridge.client().send_command(ServerCommand::Respawn {
                    player: EntityId::new(player),
                });
            }
        } else if !event.repeat && !*camera_lock {
            // Station controls first: they are one-shot
            // keys, and letting them also move the camera
            // would make "fire" tilt the view.
            if event.physical_key == PhysicalKey::Code(KeyCode::KeyT) {
                menu_screen.open_chat();
            } else if event.physical_key == PhysicalKey::Code(KeyCode::Tab) {
                menu_screen.open_picker();
            } else if event.physical_key == PhysicalKey::Code(KeyCode::KeyE) {
                if let (Some(bridge), Some(view)) = (net_bridge.as_ref(), world_view.as_ref()) {
                    if view.our_station().is_some() {
                        bridge.client().send_command(ServerCommand::ExitStation {
                            player: EntityId::nil(),
                        });
                    } else if let Some(station) = view.nearest_own_station() {
                        bridge.client().send_command(ServerCommand::EnterStation {
                            player: EntityId::nil(),
                            station: EntityId::new(station),
                        });
                    }
                }
            } else if let Some(action) = station_action_for_key(event.physical_key) {
                *pending_station_action = Some(action);
            } else if let Some(key) = map_winit_key(event.physical_key) {
                controller.handle_keyboard(key, true);
            }
        }
    } else if pressed {
        // Held arrows would race through the list; one
        // press is one step, which is what a menu wants.
        if !event.repeat {
            let key = key_to_menu_key(&event.logical_key);
            let text = match &event.logical_key {
                Key::Character(chars) => chars.chars().next(),
                _ => None,
            };
            let input = key
                .map(|code| MenuInput::Key {
                    code,
                    modifiers: *interface_modifiers,
                })
                .or_else(|| text.map(MenuInput::Text));
            if let Some(input) = input {
                if let Some(command) = menu_screen.handle(input) {
                    if apply_menu_command(command, rig, menu_screen, net_bridge, renderer) {
                        control_flow.exit();
                    }
                }
            }
        }
    } else if menu_screen.screen() == Screen::Playing && !*camera_lock {
        if let Some(key) = map_winit_key(event.physical_key) {
            controller.handle_keyboard(key, false);
        }
    }
}

fn mouse_input(app: &mut App, state: ElementState, control_flow: &EventLoopWindowTarget<()>) {
    let App {
        rig,
        menu_screen,
        net_bridge,
        renderer,
        mouse_captured,
        left_dragging,
        last_cursor,
        cursor_pos,
        camera_lock,
        ..
    } = app;
    let pressed = matches!(state, ElementState::Pressed);
    if menu_screen.screen() == Screen::Playing {
        // With the pointer captured, buttons are not part
        // of looking; only the fallback drag reads them.
        if !*mouse_captured {
            *left_dragging = pressed && !*camera_lock;
            if !*left_dragging {
                *last_cursor = None;
            }
        }
    } else {
        // `MouseInput` carries no position on this winit
        // version, so the click uses the cursor's last
        // known place. That is `cursor_pos`, updated by
        // every move: `last_cursor` is cleared whenever
        // play starts or pauses, and a click without a
        // move in between has no other witness.
        //
        // Press and release are both forwarded: the
        // screen fires a press immediately (the legacy
        // path) and a release completes a click only when
        // the press did not already fire it.
        let point = cursor_pos.map(|(x, y)| glam::Vec2::new(x as f32, y as f32));
        if let Some(point) = point {
            let input = if pressed {
                MenuInput::PointerPressed(point)
            } else {
                MenuInput::PointerReleased(point)
            };
            if let Some(command) = menu_screen.handle(input) {
                if apply_menu_command(command, rig, menu_screen, net_bridge, renderer) {
                    control_flow.exit();
                }
            }
        }
    }
}

fn cursor_moved(app: &mut App, x: f64, y: f64, control_flow: &EventLoopWindowTarget<()>) {
    let App {
        rig,
        menu_screen,
        controller,
        net_bridge,
        renderer,
        left_dragging,
        last_cursor,
        cursor_pos,
        mouse_captured,
        ..
    } = app;
    *cursor_pos = Some((x, y));
    if menu_screen.screen() == Screen::Playing {
        // With the pointer captured, raw `MouseMotion`
        // drives the camera; cursor position is irrelevant
        // and re-centring it here caused visible jerks.
        if !*mouse_captured {
            if *left_dragging {
                if let Some((previous_x, previous_y)) = *last_cursor {
                    controller.handle_mouse((x - previous_x) as f32, (y - previous_y) as f32);
                }
                *last_cursor = Some((x, y));
            } else {
                *last_cursor = Some((x, y));
            }
        }
    } else {
        let point = glam::Vec2::new(x as f32, y as f32);
        if let Some(command) = menu_screen.handle(MenuInput::PointerMoved(point)) {
            if apply_menu_command(command, rig, menu_screen, net_bridge, renderer) {
                control_flow.exit();
            }
        }
        *last_cursor = Some((x, y));
    }
}

fn mouse_wheel(app: &mut App, delta: MouseScrollDelta, control_flow: &EventLoopWindowTarget<()>) {
    let App {
        rig,
        menu_screen,
        net_bridge,
        renderer,
        ..
    } = app;
    if menu_screen.screen() != Screen::Playing {
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y,
            MouseScrollDelta::PixelDelta(position) => -(position.y as f32) / 56.0,
        };
        if let Some(command) = menu_screen.handle(MenuInput::Wheel(lines)) {
            if apply_menu_command(command, rig, menu_screen, net_bridge, renderer) {
                control_flow.exit();
            }
        }
    }
}

fn focus_lost(app: &mut App) {
    app.left_dragging = false;
    app.last_cursor = None;
    if app.mouse_captured {
        app.mouse_captured = false;
        let _ = app
            .window
            .set_cursor_grab(winit::window::CursorGrabMode::None);
        app.window.set_cursor_visible(true);
    }
}
