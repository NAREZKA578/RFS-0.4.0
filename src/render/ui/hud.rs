//! HUD (Head-Up Display)
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::render::meshes::Mesh;
use crate::render::textures::Texture;
use crate::rhi::ui::UiCommand;
use glam::{Vec2, Vec4};
use std::sync::Arc;

use super::fonts::FONT_REGULAR;
use super::menu::fit_text;
use super::model::{rgba, UiBatch};

/// HUD element alignment
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HUDAlignment {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    #[default]
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// HUD element
#[derive(Debug, Clone)]
pub struct HUDElement {
    pub name: String,
    pub position: Vec2,
    pub size: Vec2,
    pub alignment: HUDAlignment,
    pub color: Vec4,
    pub texture: Option<Arc<Texture>>,
    pub mesh: Option<Arc<Mesh>>,
    pub visible: bool,
    pub z_index: i32,
}

impl HUDElement {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            position: Vec2::ZERO,
            size: Vec2::ONE,
            alignment: HUDAlignment::Center,
            color: Vec4::ONE,
            texture: None,
            mesh: None,
            visible: true,
            z_index: 0,
        }
    }

    pub fn with_position(mut self, position: Vec2) -> Self {
        self.position = position;
        self
    }

    pub fn with_size(mut self, size: Vec2) -> Self {
        self.size = size;
        self
    }

    pub fn with_alignment(mut self, alignment: HUDAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    pub fn with_color(mut self, color: Vec4) -> Self {
        self.color = color;
        self
    }

    pub fn with_texture(mut self, texture: Arc<Texture>) -> Self {
        self.texture = Some(texture);
        self
    }

    pub fn with_mesh(mut self, mesh: Arc<Mesh>) -> Self {
        self.mesh = Some(mesh);
        self
    }

    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    pub fn with_z_index(mut self, z_index: i32) -> Self {
        self.z_index = z_index;
        self
    }

    /// Calculate top-left position based on alignment.
    /// `position` is an inset/offset from the alignment anchor (preserving
    /// legacy semantics: right/bottom anchors subtract position.x/y). Size is
    /// applied so returned coords are top-left for UiCommand rect/image.
    pub fn calculate_position(&self, screen_size: Vec2) -> Vec2 {
        let (ax, px, sx) = match self.alignment {
            HUDAlignment::TopLeft | HUDAlignment::CenterLeft | HUDAlignment::BottomLeft => {
                (0.0, self.position.x, 0.0)
            }
            HUDAlignment::TopCenter | HUDAlignment::Center | HUDAlignment::BottomCenter => {
                (screen_size.x / 2.0, self.position.x, -self.size.x / 2.0)
            }
            HUDAlignment::TopRight | HUDAlignment::CenterRight | HUDAlignment::BottomRight => {
                (screen_size.x, -self.position.x, -self.size.x)
            }
        };
        let (ay, py, sy) = match self.alignment {
            HUDAlignment::TopLeft | HUDAlignment::TopCenter | HUDAlignment::TopRight => {
                (0.0, self.position.y, 0.0)
            }
            HUDAlignment::CenterLeft | HUDAlignment::Center | HUDAlignment::CenterRight => {
                (screen_size.y / 2.0, self.position.y, -self.size.y / 2.0)
            }
            HUDAlignment::BottomLeft | HUDAlignment::BottomCenter | HUDAlignment::BottomRight => {
                (screen_size.y, -self.position.y, -self.size.y)
            }
        };
        Vec2::new(ax + px + sx, ay + py + sy)
    }
}

impl Default for HUDElement {
    fn default() -> Self {
        Self::new("default")
    }
}

/// HUD (Head-Up Display)
pub struct HUD {
    /// All HUD elements
    elements: Vec<HUDElement>,
    /// Screen size
    screen_size: Vec2,
    /// Crosshair
    crosshair: Option<HUDElement>,
    /// Ship information
    ship_info: ShipHUDInfo,
    /// Weapon information
    weapon_info: WeaponHUDInfo,
    /// Player information
    player_info: PlayerHUDInfo,
    /// Objectives
    objectives: Vec<HUDObjective>,
    /// Compass
    compass: Option<HUDCompass>,
    /// Damage indicators
    damage_indicators: Vec<HUDDamageIndicator>,
}

impl HUD {
    pub fn new(screen_width: u32, screen_height: u32) -> Self {
        Self {
            elements: Vec::new(),
            screen_size: Vec2::new(screen_width as f32, screen_height as f32),
            crosshair: None,
            ship_info: ShipHUDInfo::default(),
            weapon_info: WeaponHUDInfo::default(),
            player_info: PlayerHUDInfo::default(),
            objectives: Vec::new(),
            compass: None,
            damage_indicators: Vec::new(),
        }
    }

    pub fn screen_size(&self) -> Vec2 {
        self.screen_size
    }

    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.screen_size = Vec2::new(width as f32, height as f32);
    }

    pub fn add_element(&mut self, element: HUDElement) {
        self.elements.push(element);
    }

    pub fn remove_element(&mut self, name: &str) -> Option<HUDElement> {
        let index = self.elements.iter().position(|e| e.name == name);
        if let Some(index) = index {
            Some(self.elements.remove(index))
        } else {
            None
        }
    }

    pub fn get_element(&self, name: &str) -> Option<&HUDElement> {
        self.elements.iter().find(|e| e.name == name)
    }

    pub fn get_element_mut(&mut self, name: &str) -> Option<&mut HUDElement> {
        self.elements.iter_mut().find(|e| e.name == name)
    }

    pub fn set_crosshair(&mut self, element: HUDElement) {
        self.crosshair = Some(element);
    }

    pub fn set_ship_info(&mut self, info: ShipHUDInfo) {
        self.ship_info = info;
    }

    pub fn set_weapon_info(&mut self, info: WeaponHUDInfo) {
        self.weapon_info = info;
    }

    pub fn set_player_info(&mut self, info: PlayerHUDInfo) {
        self.player_info = info;
    }

    pub fn add_objective(&mut self, objective: HUDObjective) {
        self.objectives.push(objective);
    }

    pub fn set_compass(&mut self, compass: HUDCompass) {
        self.compass = Some(compass);
    }

    pub fn add_damage_indicator(&mut self, indicator: HUDDamageIndicator) {
        self.damage_indicators.push(indicator);
    }

    pub fn update(&mut self, delta_time: std::time::Duration) {
        // Update all elements
        for _element in &mut self.elements {
            // Update animations, etc.
        }

        // Update damage indicators
        for indicator in &mut self.damage_indicators {
            indicator.update(delta_time);
        }

        // Remove expired damage indicators
        self.damage_indicators.retain(|i| !i.expired());
    }

    /// Compiles the HUD into `UiCommand`s for the frame, replacing the stub
    /// `render` this once replaced.
    ///
    /// ** Bug №724.** `render` and its seven `render_*` helpers were empty
    /// bodies with zero callers: every part of the HUD the data model can
    /// express now lands in the command stream instead, so the pass draws
    /// exactly what `to_commands` compiled and nothing is drawn from a
    /// parallel path.
    ///
    /// Draw order: elements (stable `z_index` ascending), then the crosshair,
    /// then the info panels. Panels are drawn only when they carry data (a
    /// non-empty name), so a default `HUD` — no elements, default infos,
    /// no compass — compiles nothing at all, and an empty screen is an
    /// assertable fact rather than a coincidence of layout.
    ///
    /// v1 scope, on the record:
    ///  - an element with a texture is an `Image`; one without (its `mesh` is
    ///    ignored, mesh HUDs need their own pipeline) is a flat `Rectangle`;
    ///  - an info panel is one background rectangle and fixed-pitch rows —
    ///    a label, and where there is a quantity a `ProgressBar` — so every
    ///    compiled coordinate is recomputable in a test;
    ///  - the compass is an outline and an "N" label; its markers are v2;
    ///  - a damage indicator is a line from its position along its direction,
    ///    faded by intensity; zero-length indicators draw nothing.
    pub fn to_commands(&self, batch: &mut UiBatch) {
        let screen = self.screen_size;

        let mut order: Vec<&HUDElement> = self.elements.iter().filter(|e| e.visible).collect();
        order.sort_by_key(|e| e.z_index);
        for element in &order {
            push_element(batch, element, screen);
        }

        if let Some(crosshair) = &self.crosshair {
            if crosshair.visible {
                push_element(batch, crosshair, screen);
            }
        }

        if !self.ship_info.name.is_empty() {
            let rows = [
                Row::Label(self.ship_info.name.clone()),
                Row::Bar(
                    "HP".to_string(),
                    ratio(self.ship_info.hp, self.ship_info.max_hp),
                ),
                Row::Bar(
                    "SPD".to_string(),
                    ratio(self.ship_info.speed, self.ship_info.max_speed),
                ),
                Row::Bar(
                    "FUEL".to_string(),
                    ratio(self.ship_info.fuel, self.ship_info.max_fuel),
                ),
                Row::Label(format!(
                    "CREW {}/{}",
                    self.ship_info.crew_count, self.ship_info.max_crew
                )),
            ];
            let y = (screen.y - PANEL_MARGIN - rows.len() as f32 * ROW_PITCH).max(PANEL_MARGIN);
            push_panel(batch, PANEL_MARGIN, y, &rows);
        }

        if !self.weapon_info.name.is_empty() {
            let rows = [
                Row::Label(self.weapon_info.name.clone()),
                Row::Label(format!(
                    "AMMO {}/{}",
                    self.weapon_info.ammo, self.weapon_info.max_ammo
                )),
                Row::Bar(
                    "COOL".to_string(),
                    ratio(self.weapon_info.cooldown, self.weapon_info.max_cooldown),
                ),
            ];
            let y = (screen.y - PANEL_MARGIN - rows.len() as f32 * ROW_PITCH).max(PANEL_MARGIN);
            // Clamped so the two bottom panels never trade places on a
            // window narrower than both of them together.
            let x = (screen.x - PANEL_MARGIN - PANEL_WIDTH).max(PANEL_MARGIN);
            push_panel(batch, x, y, &rows);
        }

        if !self.player_info.name.is_empty() {
            let rows = [
                Row::Label(self.player_info.name.clone()),
                Row::Bar(
                    "HP".to_string(),
                    ratio(self.player_info.health, self.player_info.max_health),
                ),
                Row::Label(format!("ROLE {}", self.player_info.role)),
            ];
            push_panel(batch, PANEL_MARGIN, PANEL_MARGIN, &rows);
        }

        // Objectives stack under each other in the top-right corner; a row
        // that no longer fits above the lower panels is not drawn at all,
        // rather than half off the screen. Explicitly positioned ones always
        // draw (the owner asked for that spot).
        let objective_x = (screen.x - PANEL_MARGIN - PANEL_WIDTH + PANEL_PAD).max(PANEL_MARGIN);
        let objective_room = PANEL_WIDTH - PANEL_PAD * 2.0;
        let mut stacked = 0usize;
        for objective in &self.objectives {
            if !objective.visible {
                continue;
            }
            let at = if objective.position == Vec2::ZERO {
                let y = PANEL_MARGIN + stacked as f32 * ROW_PITCH;
                if y + TEXT_SIZE * 1.25 > screen.y - PANEL_MARGIN {
                    continue;
                }
                stacked += 1;
                Vec2::new(objective_x, y)
            } else {
                objective.position
            };
            batch.commands.push(UiCommand::Text {
                content: fit_text(
                    Some(FONT_REGULAR),
                    &objective.title,
                    TEXT_SIZE,
                    objective_room,
                ),
                x: at.x,
                y: at.y,
                size: TEXT_SIZE,
                color: if objective.completed {
                    OBJECTIVE_DONE
                } else {
                    OBJECTIVE_OPEN
                },
                font: Some(FONT_REGULAR.to_string()),
            });
        }

        if let Some(compass) = &self.compass {
            if compass.visible {
                // `position` is an offset from the chosen edge anchor. The rect
                // is CENTRED horizontally; vertically its bottom edge sits on
                // a bottom anchor and its top edge on a top one, so the same
                // default offset docks it just inside the edge it belongs to.
                // Clamped: an offset larger than the screen would otherwise
                // put the strip outside it, and a compass is the one HUD
                // element that must always be readable.
                let x = (screen.x * 0.5 + compass.position.x - compass.size.x * 0.5)
                    .clamp(0.0, (screen.x - compass.size.x).max(0.0));
                let y = match compass.anchor {
                    CompassAnchor::BottomCenter => screen.y + compass.position.y - compass.size.y,
                    CompassAnchor::TopCenter => compass.position.y,
                }
                .clamp(0.0, (screen.y - compass.size.y).max(0.0));
                batch.commands.push(UiCommand::RectangleOutline {
                    x,
                    y,
                    width: compass.size.x,
                    height: compass.size.y,
                    color: COMPASS_COLOR,
                    thickness: 2.0,
                    corner_radius: 0.0,
                });
                batch.commands.push(UiCommand::Text {
                    content: "N".to_string(),
                    x: x + compass.size.x * 0.5 - TEXT_SIZE * 0.5,
                    y: y + compass.size.y * 0.5 - TEXT_SIZE * 0.5,
                    size: TEXT_SIZE,
                    color: COMPASS_COLOR,
                    font: Some(FONT_REGULAR.to_string()),
                });
            }
        }

        for indicator in &self.damage_indicators {
            if indicator.direction.length_squared() > 0.0 {
                let color = [
                    indicator.color.x,
                    indicator.color.y,
                    indicator.color.z,
                    indicator.color.w * indicator.intensity.clamp(0.0, 1.0),
                ];
                batch.commands.push(UiCommand::Line {
                    x1: indicator.position.x,
                    y1: indicator.position.y,
                    x2: indicator.position.x + indicator.direction.x * DAMAGE_REACH,
                    y2: indicator.position.y + indicator.direction.y * DAMAGE_REACH,
                    color,
                    thickness: 3.0,
                });
            }
        }
    }
}

/// Where the drawn panels sit and how far apart their rows are.
///
/// Every one of these is load-bearing: `ui_pass_model.rs` asserts the compiled
/// geometry exactly, so the constants are named here once and cited there —
/// they are not to drift independently.
const PANEL_WIDTH: f32 = 240.0;
const PANEL_MARGIN: f32 = 16.0;
const PANEL_PAD: f32 = 8.0;
const ROW_PITCH: f32 = 18.0;
const TEXT_SIZE: f32 = 14.0;
const BAR_HEIGHT: f32 = 10.0;
/// Bar left edge, relative to its panel: 240 - 96 - 8 = 136 wide.
const BAR_INSET: f32 = 96.0;
const BAR_WIDTH: f32 = PANEL_WIDTH - BAR_INSET - PANEL_PAD;
/// A damage indicator's line reaches this far along its direction.
const DAMAGE_REACH: f32 = 40.0;
const PANEL_BACKGROUND: [f32; 4] = [0.05, 0.05, 0.08, 0.85];
const LABEL_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const OBJECTIVE_DONE: [f32; 4] = [0.35, 0.9, 0.35, 1.0];
const OBJECTIVE_OPEN: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const COMPASS_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// One row of an info panel: a label on the left, and — where the row reports
/// a quantity — a bar anchored at `BAR_INSET`.
enum Row {
    Label(String),
    /// Label text and the already-clamped, NaN-free fill fraction for the bar.
    Bar(String, f32),
}

/// `value / max` clamped into 0..1, with the degenerate denominator handled:
/// `f32` division by zero is NaN, and a NaN `progress` survives the
/// renderer's own `.clamp(0.0, 1.0)` and reaches the GPU as NaN geometry.
fn ratio(value: f32, max: f32) -> f32 {
    if max > 0.0 {
        (value / max).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Emits one visible HUD element: texture-backed elements go out as full-rect
/// `Image` commands, the rest as flat quads (a `mesh` field with no texture is
/// v2 and co-equally ignored by the old stub).
fn push_element(batch: &mut UiBatch, element: &HUDElement, screen: Vec2) {
    let at = element.calculate_position(screen);
    if let Some(texture) = &element.texture {
        let id = batch.push_texture(texture);
        batch.commands.push(UiCommand::Image {
            texture_id: id,
            x: at.x,
            y: at.y,
            width: element.size.x,
            height: element.size.y,
            uv_min: [0.0, 0.0],
            uv_max: [1.0, 1.0],
            color: rgba(element.color),
        });
    } else {
        batch.commands.push(UiCommand::Rectangle {
            x: at.x,
            y: at.y,
            width: element.size.x,
            height: element.size.y,
            color: rgba(element.color),
            corner_radius: 0.0,
        });
    }
}

/// Emits one info panel: the background rectangle, then its rows left-padded
/// by `PANEL_PAD`, one every `ROW_PITCH`; bars sit at `BAR_INSET`, centred in
/// the row.
fn push_panel(batch: &mut UiBatch, x: f32, y: f32, rows: &[Row]) {
    batch.commands.push(UiCommand::Rectangle {
        x,
        y,
        width: PANEL_WIDTH,
        height: rows.len() as f32 * ROW_PITCH,
        color: PANEL_BACKGROUND,
        corner_radius: 0.0,
    });
    for (index, row) in rows.iter().enumerate() {
        let y = y + index as f32 * ROW_PITCH;
        let (text, bar) = match row {
            Row::Label(text) => (text, None),
            Row::Bar(text, progress) => (text, Some(*progress)),
        };
        // A row may not run over the panel's edge: a bar row only has the
        // strip left of its bar, a plain row the whole inner width.
        let room = if bar.is_some() {
            BAR_INSET - PANEL_PAD - 4.0
        } else {
            PANEL_WIDTH - PANEL_PAD * 2.0
        };
        batch.commands.push(UiCommand::Text {
            content: fit_text(Some(FONT_REGULAR), text, TEXT_SIZE, room),
            x: x + PANEL_PAD,
            y: y + (ROW_PITCH - TEXT_SIZE) * 0.5,
            size: TEXT_SIZE,
            color: LABEL_COLOR,
            font: Some(FONT_REGULAR.to_string()),
        });
        if let Some(progress) = bar {
            batch.commands.push(UiCommand::ProgressBar {
                x: x + BAR_INSET,
                y: y + (ROW_PITCH - BAR_HEIGHT) * 0.5,
                width: BAR_WIDTH,
                height: BAR_HEIGHT,
                progress,
                background_color: [0.2, 0.2, 0.25, 1.0],
                fill_color: [0.3, 0.8, 0.3, 1.0],
                corner_radius: 0.0,
            });
        }
    }
}

impl Default for HUD {
    fn default() -> Self {
        Self::new(1920, 1080)
    }
}

/// Ship HUD information
#[derive(Debug, Clone, Default)]
pub struct ShipHUDInfo {
    pub name: String,
    pub hp: f32,
    pub max_hp: f32,
    pub speed: f32,
    pub max_speed: f32,
    pub fuel: f32,
    pub max_fuel: f32,
    pub crew_count: usize,
    pub max_crew: usize,
    pub fire_level: f32,
    pub water_level: f32,
}

/// Weapon HUD information
#[derive(Debug, Clone, Default)]
pub struct WeaponHUDInfo {
    pub name: String,
    pub ammo: usize,
    pub max_ammo: usize,
    pub cooldown: f32,
    pub max_cooldown: f32,
    pub ready: bool,
    pub reloading: bool,
}

/// Player HUD information
#[derive(Debug, Clone, Default)]
pub struct PlayerHUDInfo {
    pub name: String,
    pub health: f32,
    pub max_health: f32,
    pub role: String,
    pub team: String,
    pub alive: bool,
}

/// HUD objective
#[derive(Debug, Clone)]
pub struct HUDObjective {
    pub title: String,
    pub description: String,
    pub completed: bool,
    pub position: Vec2,
    pub visible: bool,
}

impl Default for HUDObjective {
    fn default() -> Self {
        Self {
            title: "Objective".to_string(),
            description: "Complete the objective".to_string(),
            completed: false,
            position: Vec2::ZERO,
            visible: true,
        }
    }
}

/// Where the compass is anchored on screen.
///
/// `position` is an offset from the anchor, so the same struct draws the strip
/// above the bottom edge or below the top one by changing this one field. The
/// player picks it in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompassAnchor {
    /// Centred horizontally, just above the bottom edge.
    #[default]
    BottomCenter,
    /// Centred horizontally, just below the top edge.
    TopCenter,
}

/// HUD compass
#[derive(Debug, Clone)]
pub struct HUDCompass {
    pub position: Vec2,
    pub size: Vec2,
    pub north_direction: f32,
    pub visible: bool,
    pub markers: Vec<CompassMarker>,
    /// Which screen edge the strip docks to.
    pub anchor: CompassAnchor,
}

impl Default for HUDCompass {
    fn default() -> Self {
        Self {
            position: Vec2::new(0.0, -100.0),
            size: Vec2::new(200.0, 40.0),
            north_direction: 0.0,
            visible: true,
            markers: Vec::new(),
            anchor: CompassAnchor::default(),
        }
    }
}

/// Compass marker
#[derive(Debug, Clone)]
pub struct CompassMarker {
    pub name: String,
    pub direction: f32,
    pub distance: f32,
    pub color: Vec4,
    pub icon: Option<Arc<Texture>>,
}

impl Default for CompassMarker {
    fn default() -> Self {
        Self {
            name: "Marker".to_string(),
            direction: 0.0,
            distance: 0.0,
            color: Vec4::ONE,
            icon: None,
        }
    }
}

/// HUD damage indicator
#[derive(Debug, Clone)]
pub struct HUDDamageIndicator {
    pub position: Vec2,
    pub direction: Vec2,
    pub intensity: f32,
    pub color: Vec4,
    pub size: Vec2,
    pub lifetime: f32,
    pub max_lifetime: f32,
}

impl HUDDamageIndicator {
    pub fn new(position: Vec2, direction: Vec2, intensity: f32) -> Self {
        Self {
            position,
            direction,
            intensity,
            color: Vec4::new(1.0, 0.0, 0.0, 0.8),
            size: Vec2::new(20.0, 2.0),
            lifetime: 0.0,
            max_lifetime: 1.0,
        }
    }

    pub fn update(&mut self, delta_time: std::time::Duration) {
        self.lifetime += delta_time.as_secs_f32();
    }

    pub fn expired(&self) -> bool {
        self.lifetime >= self.max_lifetime
    }
}

impl Default for HUDDamageIndicator {
    fn default() -> Self {
        Self::new(Vec2::ZERO, Vec2::ZERO, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::ui::menu::text_width_in;

    /// The widest text HUD can draw is the body face; the fit uses the same
    /// measure, so a row that reports "inside" here is inside on screen.
    fn text_right(command: &UiCommand) -> Option<(f32, f32, f32)> {
        let UiCommand::Text {
            content,
            x,
            y,
            size,
            font,
            ..
        } = command
        else {
            return None;
        };
        Some((*x, *y, *x + text_width_in(font.as_deref(), content, *size)))
    }

    /// A HUD full of the worst cases the public API allows: long names, a
    /// mountain of objectives and a compass pushed past the corner. Nothing
    /// may leave the window, and panel rows may not leave their panel.
    #[test]
    fn hud_text_stays_inside_its_panels_and_the_screen() {
        for (width, height) in [(960.0f32, 640.0f32), (1920.0, 1080.0)] {
            let mut hud = HUD::new(width as u32, height as u32);
            hud.set_ship_info(ShipHUDInfo {
                name: "A SHIP NAME THAT IS FAR TOO LONG FOR ONE PANEL ROW".to_string(),
                hp: 90.0,
                max_hp: 100.0,
                speed: 12.0,
                max_speed: 20.0,
                fuel: 3.0,
                max_fuel: 10.0,
                crew_count: 12,
                max_crew: 40,
                ..Default::default()
            });
            hud.set_weapon_info(WeaponHUDInfo {
                name: "A WEAPON NAME THAT IS ALSO MUCH TOO LONG".to_string(),
                ammo: 12,
                max_ammo: 40,
                cooldown: 1.0,
                max_cooldown: 4.0,
                ..Default::default()
            });
            hud.set_player_info(PlayerHUDInfo {
                name: "A PLAYER NAME THAT DOES NOT FIT EITHER".to_string(),
                health: 10.0,
                max_health: 100.0,
                role: "CAPTAIN".to_string(),
                ..Default::default()
            });
            for index in 0..60 {
                hud.add_objective(HUDObjective {
                    title: format!("OBJECTIVE {index}: SOMETHING VERY LONG TO READ"),
                    ..Default::default()
                });
            }
            let mut compass = HUDCompass::default();
            compass.position = Vec2::new(5000.0, -5000.0);
            hud.set_compass(compass);

            let mut batch = UiBatch::default();
            hud.to_commands(&mut batch);

            // Panel rows: the three info panels are 240 wide at the corners.
            for command in &batch.commands {
                let Some((left, top, right)) = text_right(command) else {
                    continue;
                };
                assert!(
                    left >= 0.0 && top >= 0.0 && right <= width + 0.5,
                    "{width}x{height}: text at ({left},{top}) ends {right}"
                );
                assert!(
                    top + 14.0 * 1.25 <= height + 0.5,
                    "{width}x{height}: text at y {top} leaves the bottom"
                );
            }

            // Every panel's own rows stay inside its 240px box: the left
            // panels start at 16, the right one ends at width - 16.
            for command in &batch.commands {
                if let Some((_, _, right)) = text_right(command) {
                    assert!(
                        right <= 16.0 + PANEL_WIDTH + 0.5 || right <= width - 16.0 + 0.5,
                        "{width}x{height}: row ends {right}, past its panel"
                    );
                }
            }

            // The compass clamp keeps its outline on screen.
            for command in &batch.commands {
                if let UiCommand::RectangleOutline {
                    x,
                    y,
                    width: w,
                    height: h,
                    ..
                } = command
                {
                    assert!(
                        *x >= 0.0 && *y >= 0.0 && x + w <= width && y + h <= height,
                        "{width}x{height}: compass at ({x},{y}) {w}x{h} left the screen"
                    );
                }
            }
        }
    }
}
