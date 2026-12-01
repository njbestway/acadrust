//! P0-2: dynamic-block evaluation (core action subset).
//!
//! [`CadDocument::evaluate_dynamic_block`] re-evaluates an INSERT's dynamic
//! block from its *definition* geometry plus a parameter state, instead of
//! reading the baked anonymous representation. The parameter state layers:
//! definition defaults ← the INSERT's saved evaluation cache ← caller
//! overrides (by property display name).
//!
//! # Covered semantics (v5)
//! - **Visibility**: exact per-state entity filtering via the visibility
//!   parameter's `all_blocks` / per-state `visible_blocks` membership.
//! - **Stretch**: vertex-level stretch using the action's recorded entity
//!   handles and point indexes inside the stretch frame (2 points = rectangle,
//!   3+ = polygon). With no recorded indexes, Line/LwPolyline/Polyline3D
//!   vertices are tested against the frame individually; other entities move
//!   rigidly when their anchor lies inside the frame. The action's `codes`
//!   (DXF group-code bindings) are not interpreted.
//! - **Move / Rotate / Scale / Flip**: driven by Point/Linear/XY/Polar/
//!   Rotation/Flip parameters. The action's recorded selection set is the
//!   subset of its `dependencies` handles that name definition entities
//!   (AutoCAD stores the affected entities among the dependencies, next to
//!   grip/parameter objects); only those entities are transformed. When no
//!   dependency names an entity the action falls back to the *whole*
//!   definition geometry and `report.whole_block_actions` counts it.
//! - **Array**: rectangular replication of the selection set, reusing the
//!   MINSERT grid pattern. An XY parameter drives a 2-D grid (columns along X
//!   from `column_offset`, rows along Y from `row_offset`); a Linear/Polar
//!   parameter drives a single row along its direction. Cell counts are
//!   `floor(distance / spacing)` (matching AutoCAD's baked representations),
//!   the grid origin is the parameter base point, and each copy is placed by
//!   its anchor at a grid cell. AutoCAD additionally insets the grid by half
//!   the selection extent on the row axis; v3 reproduces counts, spacing and
//!   column positions exactly but not that constant phase inset.
//! - **Lookup**: table-driven parameter propagation. A lookup parameter's
//!   selected text label matches a row of the action's `expressions` grid
//!   (the label column is the one whose `node_id` equals the parameter's
//!   evaluation node id); the remaining columns then write their row values
//!   into the parameters they reference (`node_id` → evaluation node id,
//!   `connection_name` selects the X/Y/Distance/Angle axis). Lookup runs in a
//!   pre-pass before the geometric actions so the driven Move/Stretch/Rotate/
//!   Scale/Array see the propagated values. An unmatched (custom) label keeps
//!   the saved parameter values; a malformed table or non-numeric output is
//!   reported unsupported.
//! - **PolarStretch (v5, distance-driven subset)**: stretches the bound
//!   vertices (`bindings`, with point indexes) and rigidly moves the `handles`
//!   set along the polar direction; the displacement is the polar vector
//!   difference `polar(cur) - polar(def)` scaled by `distance_multiplier` and
//!   rotated by `angle_offset`. AutoCAD also rotates the selection about the
//!   parameter base point as the driving angle changes; that rotation is not
//!   modeled, so any angle change is reported unsupported (stored geometry
//!   kept) rather than silently mis-drawn.
//! - **Chained actions** execute in dependency order (Kahn topological sort
//!   over `BlockAction::dependencies`); actions left in a cycle are skipped
//!   and reported, never executed.
//!
//! # Explicitly unsupported (reported, never silent)
//! The PolarStretch rotation component (angle-changing states),
//! constraint-driven and user parameters, and unrecognized (unknown/proxy)
//! action nodes.
//! They leave the geometry untouched and appear in `report.unsupported`, so
//! [`DynamicEvalReport::is_faithful`] is false and the EXPLODE integration
//! falls back to the referenced block's stored geometry.
//!
//! Other boundaries: the parameter `chain_actions` flag is not honored
//! (every action executes); an unknown visibility state name disables
//! filtering; a zero `distance_multiplier` is treated as unset (1.0).

use super::dynamic_properties::{angle, cache_flip, cache_points, cache_text, points};
use super::xref::{point_in_polygon, rectangle_corners};
use super::CadDocument;
use crate::entities::{EntityType, ExtendedEntityData, MirrorOptions};
use crate::error::DxfError;
use crate::objects::{
    BlockActionOffsets, BlockArrayAction, BlockBasePointAction, BlockEvalValue, BlockFlipAction,
    BlockLookupAction, BlockMoveAction, BlockPolarStretchAction, BlockStretchAction,
    BlockVisibilityParameter, BlockVisibilityState, DynamicBlockData, ObjectType,
};
use crate::types::{Handle, Transform, Vector2, Vector3};
use std::collections::{HashMap, HashSet, VecDeque};

/// Result of evaluating one dynamic-block INSERT.
#[derive(Debug, Clone)]
pub struct DynamicBlockEvaluation {
    /// The dynamic definition block the geometry was evaluated from.
    pub definition: Handle,
    /// Definition block base point; `entities` are in definition coordinates
    /// (base point NOT yet subtracted).
    pub base_point: Vector3,
    /// Visibility-filtered, action-transformed geometry (clones; the document
    /// is never mutated). Parameter/grip marker entities and block markers
    /// are excluded.
    pub entities: Vec<EntityType>,
    pub report: DynamicEvalReport,
}

/// What the evaluator did, and what it deliberately did not do.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DynamicEvalReport {
    /// Active visibility state name, when the definition carries a
    /// visibility parameter.
    pub visibility_state: Option<String>,
    /// Names of actions executed, in dependency order.
    pub executed: Vec<String>,
    /// Actions left untouched because they are outside the v1 subset (or
    /// malformed beyond repair). Their saved-state effect is NOT reproduced.
    pub unsupported: Vec<String>,
    /// Actions skipped because their dependency chain contains a cycle.
    pub cyclic: Vec<String>,
    /// How many executed actions fell back to the whole definition geometry
    /// because their dependencies name no definition entity (Move/Rotate/
    /// Scale/Flip with no recorded selection set).
    pub whole_block_actions: usize,
}

impl DynamicEvalReport {
    /// Whether the evaluation reproduces the full dynamic semantics: no
    /// unsupported or cyclic actions were left behind. The EXPLODE
    /// integration only substitutes evaluated geometry when this holds.
    pub fn is_faithful(&self) -> bool {
        self.unsupported.is_empty() && self.cyclic.is_empty()
    }
}

impl CadDocument {
    /// Evaluate the dynamic block referenced by `insert`.
    ///
    /// `params` overrides saved/definition values by property display name
    /// (e.g. `("Distance1", BlockEvalValue::Real(120.0))`,
    /// `("Visibility1", BlockEvalValue::Text("Open".into()))`,
    /// `("Flip1", BlockEvalValue::Short(1))`). Names match exactly first,
    /// then case-insensitively; unknown names are ignored.
    ///
    /// Returns an error when the INSERT has no resolvable dynamic definition
    /// or the definition's evaluation graph is missing — callers fall back to
    /// the referenced block's stored geometry.
    pub fn evaluate_dynamic_block(
        &self,
        insert: Handle,
        params: &[(String, BlockEvalValue)],
    ) -> Result<DynamicBlockEvaluation, DxfError> {
        let definition = self
            .dynamic_definition_for_insert(insert)
            .filter(|&def| self.is_dynamic_block(def))
            .ok_or_else(|| String::from("INSERT does not reference a dynamic block"))?;
        self.evaluate_dynamic_definition(definition, insert, params)
    }

    /// Evaluate with an already-resolved definition handle (EXPLODE hook).
    pub(crate) fn evaluate_dynamic_definition(
        &self,
        definition: Handle,
        insert: Handle,
        params: &[(String, BlockEvalValue)],
    ) -> Result<DynamicBlockEvaluation, DxfError> {
        let graph = self
            .block_graph(definition)
            .ok_or_else(|| String::from("Dynamic definition has no evaluation graph"))?;
        let record = self
            .block_records
            .iter()
            .find(|br| br.handle == definition)
            .ok_or_else(|| String::from("Dynamic definition block record missing"))?;
        let base_point = self
            .get_entity(record.block_entity_handle)
            .and_then(|entity| match entity {
                EntityType::Block(block) => Some(block.base_point),
                _ => None,
            })
            .unwrap_or(record.base_point);

        let mut report = DynamicEvalReport::default();
        let mut states = self.build_param_states(graph, insert, params, &mut report.unsupported);

        // ── geometry: definition entities minus markers, visibility-filtered ──
        let mut entities: Vec<EntityType> = record
            .entity_handles
            .iter()
            .filter_map(|handle| {
                self.entity_index
                    .get(handle)
                    .map(|&idx| self.entities[idx].as_ref().clone())
            })
            .filter(|entity| !is_marker(entity))
            .collect();
        if let Some(visibility) = states.iter().find_map(|state| match &state.kind {
            ParamKind::Visibility {
                all_blocks,
                states,
                current,
            } => Some((all_blocks, states, current)),
            _ => None,
        }) {
            let (all_blocks, choices, current) = visibility;
            report.visibility_state = Some(current.clone());
            if let Some(active) = choices.iter().find(|state| state.name == *current) {
                entities.retain(|entity| {
                    let handle = entity.common().handle;
                    !all_blocks.contains(&handle) || active.visible_blocks.contains(&handle)
                });
            }
        }

        // ── actions in dependency order ──
        let definition_entities: HashSet<Handle> = record.entity_handles.iter().copied().collect();
        let actions = collect_actions(graph, &self.objects);
        let (ordered, cyclic) = order_actions(&actions);
        for index in &cyclic {
            report.cyclic.push(actions[*index].name.clone());
        }
        // ── Lookup pre-pass: propagate table values into driven parameters
        // before any geometric action reads them. Lookup columns reference
        // parameters by their evaluation node id, not the graph node id. ──
        let node_by_id: HashMap<i32, Handle> = states
            .iter()
            .filter(|state| state.node_id > 0)
            .map(|state| (state.node_id, state.handle))
            .collect();
        for index in &ordered {
            let action = &actions[*index];
            if let ActionKind::Lookup(lookup) = &action.kind {
                resolve_lookup(action, lookup, &mut states, &node_by_id, &mut report);
            }
        }
        let mut by_handle: HashMap<Handle, usize> = entities
            .iter()
            .enumerate()
            .map(|(index, entity)| (entity.common().handle, index))
            .collect();
        for index in &ordered {
            let action = &actions[*index];
            let feeds = driving_handles(graph, action);
            let driving: Vec<&ParamState> = states
                .iter()
                .filter(|state| feeds.contains(&state.handle))
                .collect();
            match &action.kind {
                ActionKind::Unsupported => {
                    report.unsupported.push(action.name.clone());
                }
                ActionKind::Lookup(_) => {
                    // Already resolved in the pre-pass above.
                }
                ActionKind::Move(move_action) => {
                    let selection = action_selection(&action.deps, &definition_entities);
                    let delta = translation_delta(&driving, &move_action.offsets);
                    if delta.length_squared() > 1e-24 {
                        let transform = Transform::from_translation(delta);
                        for_each_selected(&mut entities, selection.as_ref(), |entity| {
                            entity.as_entity_mut().apply_transform(&transform);
                        });
                    }
                    report.executed.push(action.name.clone());
                    if selection.is_none() {
                        report.whole_block_actions += 1;
                    }
                }
                ActionKind::Rotate(rotate) => {
                    let selection = action_selection(&action.deps, &definition_entities);
                    let angle_delta: f64 = driving
                        .iter()
                        .map(|state| match &state.kind {
                            ParamKind::Rotation {
                                def_value,
                                cur_value,
                            } => cur_value - def_value,
                            ParamKind::Polar {
                                def_angle,
                                cur_angle,
                                ..
                            } => cur_angle - def_angle,
                            _ => 0.0,
                        })
                        .sum();
                    if angle_delta.abs() > 1e-12 {
                        let transform = Transform::from_rotation_with_origin(
                            Vector3::new(0.0, 0.0, 1.0),
                            angle_delta,
                            rotate.action.base_point,
                        );
                        for_each_selected(&mut entities, selection.as_ref(), |entity| {
                            entity.as_entity_mut().apply_transform(&transform);
                        });
                    }
                    report.executed.push(action.name.clone());
                    if selection.is_none() {
                        report.whole_block_actions += 1;
                    }
                }
                ActionKind::Scale(scale) => {
                    let selection = action_selection(&action.deps, &definition_entities);
                    let mut factor = 1.0;
                    let mut valid = true;
                    for state in &driving {
                        let (def, cur) = match &state.kind {
                            ParamKind::Linear {
                                def_value,
                                cur_value,
                                ..
                            } => (*def_value, *cur_value),
                            ParamKind::Polar {
                                def_dist, cur_dist, ..
                            } => (*def_dist, *cur_dist),
                            _ => continue,
                        };
                        if def.abs() < 1e-12 || cur <= 0.0 {
                            valid = false;
                            break;
                        }
                        factor *= cur / def;
                    }
                    if !valid || factor <= 0.0 {
                        report.unsupported.push(action.name.clone());
                        continue;
                    }
                    if (factor - 1.0).abs() > 1e-12 {
                        let transform = Transform::from_scaling_with_origin(
                            Vector3::new(factor, factor, factor),
                            scale.action.base_point,
                        );
                        for_each_selected(&mut entities, selection.as_ref(), |entity| {
                            entity.as_entity_mut().apply_transform(&transform);
                        });
                    }
                    report.executed.push(action.name.clone());
                    if selection.is_none() {
                        report.whole_block_actions += 1;
                    }
                }
                ActionKind::Flip(_flip) => {
                    let selection = action_selection(&action.deps, &definition_entities);
                    let mirrors: Vec<(Vector3, Vector3)> = driving
                        .iter()
                        .filter_map(|state| match &state.kind {
                            ParamKind::Flip {
                                base,
                                end,
                                cur_state,
                            } if *cur_state == 1 => Some((*base, *end)),
                            _ => None,
                        })
                        .collect();
                    let mut degenerate = false;
                    for (first, second) in &mirrors {
                        if (*second - *first).length_squared() < 1e-24 {
                            degenerate = true;
                            break;
                        }
                    }
                    if degenerate {
                        report.unsupported.push(action.name.clone());
                        continue;
                    }
                    let options = MirrorOptions {
                        mirror_text: self.header.mirror_text,
                        ..MirrorOptions::default()
                    };
                    for (first, second) in &mirrors {
                        let transform = Transform::from_mirror_line(*first, *second);
                        for_each_selected(&mut entities, selection.as_ref(), |entity| {
                            entity.apply_mirror_with_options(&transform, options);
                        });
                    }
                    report.executed.push(action.name.clone());
                    if selection.is_none() {
                        report.whole_block_actions += 1;
                    }
                }
                ActionKind::Stretch(stretch) => {
                    let frame: Vec<Vector2> = match stretch.points.len() {
                        0 | 1 => {
                            report.unsupported.push(action.name.clone());
                            continue;
                        }
                        2 => rectangle_corners(stretch.points[0], stretch.points[1]),
                        _ => stretch.points.clone(),
                    };
                    let delta = translation_delta(&driving, &stretch.offsets);
                    if delta.length_squared() > 1e-24 {
                        for item in &stretch.handles {
                            if let Some(&index) = by_handle.get(&item.handle) {
                                stretch_entity(&mut entities[index], &item.indexes, &frame, delta);
                            }
                        }
                    }
                    report.executed.push(action.name.clone());
                }
                ActionKind::PolarStretch(polar) => {
                    // v5 distance-driven subset: stretch along the polar
                    // direction only while the driving angle is unchanged.
                    // AutoCAD's polar stretch also rotates the selection about
                    // the parameter base point as the angle changes; that
                    // rotation is not modeled, so an angle change is reported
                    // unsupported and the stored geometry is kept.
                    let angle_delta: f64 = driving
                        .iter()
                        .map(|state| match &state.kind {
                            ParamKind::Polar {
                                def_angle,
                                cur_angle,
                                ..
                            } => cur_angle - def_angle,
                            _ => 0.0,
                        })
                        .sum();
                    if angle_delta.abs() > 1e-12 {
                        report.unsupported.push(action.name.clone());
                        continue;
                    }
                    let frame: Vec<Vector2> = match polar.points.len() {
                        0 | 1 => {
                            report.unsupported.push(action.name.clone());
                            continue;
                        }
                        2 => rectangle_corners(polar.points[0], polar.points[1]),
                        _ => polar.points.clone(),
                    };
                    let offsets = BlockActionOffsets {
                        distance_multiplier: polar.distance_multiplier,
                        angle_offset: polar.angle_offset,
                        flags: 0,
                    };
                    let delta = translation_delta(&driving, &offsets);
                    if delta.length_squared() > 1e-24 {
                        for item in &polar.bindings {
                            if let Some(&index) = by_handle.get(&item.handle) {
                                stretch_entity(&mut entities[index], &item.indexes, &frame, delta);
                            }
                        }
                        for &handle in &polar.handles {
                            if let Some(&index) = by_handle.get(&handle) {
                                let entity = &mut entities[index];
                                if let Some(point) = anchor(entity) {
                                    if in_frame(&frame, point) {
                                        entity.as_entity_mut().apply_transform(
                                            &Transform::from_translation(delta),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    report.executed.push(action.name.clone());
                }
                ActionKind::Array(array) => {
                    let selection = action_selection(&action.deps, &definition_entities);
                    let Some(cells) =
                        array_cells(&driving, array.column_offset, array.row_offset)
                    else {
                        report.unsupported.push(action.name.clone());
                        continue;
                    };
                    let mut expanded: Vec<EntityType> = Vec::with_capacity(entities.len());
                    for entity in entities.drain(..) {
                        let selected = selection
                            .as_ref()
                            .map_or(true, |set| set.contains(&entity.common().handle));
                        if selected && cells.len() > 1 {
                            let origin = anchor(&entity).unwrap_or(base_point);
                            for cell in &cells {
                                let mut copy = entity.clone();
                                let transform = Transform::from_translation(*cell - origin);
                                copy.as_entity_mut().apply_transform(&transform);
                                expanded.push(copy);
                            }
                        } else {
                            expanded.push(entity);
                        }
                    }
                    entities = expanded;
                    by_handle = entities
                        .iter()
                        .enumerate()
                        .map(|(index, entity)| (entity.common().handle, index))
                        .collect();
                    report.executed.push(action.name.clone());
                    if selection.is_none() {
                        report.whole_block_actions += 1;
                    }
                }
            }
        }

        Ok(DynamicBlockEvaluation {
            definition,
            base_point,
            entities,
            report,
        })
    }

    /// Layer definition defaults ← saved INSERT cache ← caller overrides.
    /// Unmodeled driving sources (constraint/user parameters) are pushed into
    /// `unsupported` so the evaluation is never silently faithful.
    fn build_param_states(
        &self,
        graph: &crate::objects::BlockEvaluationGraph,
        insert: Handle,
        params: &[(String, BlockEvalValue)],
        unsupported: &mut Vec<String>,
    ) -> Vec<ParamState> {
        let mut result = Vec::new();
        for node in &graph.nodes {
            let Some(object) = self.objects.get(&node.expression) else {
                continue;
            };
            let visibility = match object {
                ObjectType::BlockVisibilityParameter(value) => Some(value),
                ObjectType::DynamicBlock(dynamic) => match &dynamic.data {
                    DynamicBlockData::VisibilityParameter(value) => Some(value),
                    _ => None,
                },
                _ => None,
            };
            if let Some(value) = visibility {
                result.push(visibility_state(value, self, insert, params));
                continue;
            }
            let ObjectType::DynamicBlock(dynamic) = object else {
                continue;
            };
            if let Some(name) = unmodeled_parameter_name(&dynamic.data) {
                unsupported.push(name);
            }
            let state = match &dynamic.data {
                DynamicBlockData::LinearParameter(p) => {
                    let saved = self.saved_parameter(insert, p.parameter.parameter.element.eval.node_id);
                    let (base, end) = points(&p.parameter, saved);
                    let def_value = (p.parameter.definition_end_point
                        - p.parameter.definition_base_point)
                        .length();
                    let mut cur_value = (end - base).length();
                    if let Some(value) = override_real(params, &p.distance_name) {
                        cur_value = value;
                    }
                    ParamState {
                        handle: node.expression,
                        node_id: p.parameter.parameter.element.eval.node_id,
                        kind: ParamKind::Linear {
                            base,
                            end,
                            def_value,
                            cur_value,
                        },
                    }
                }
                DynamicBlockData::RotationParameter(p) => {
                    let saved = self.saved_parameter(insert, p.parameter.parameter.element.eval.node_id);
                    let (base, end) = points(&p.parameter, saved);
                    let def_base_angle = angle(
                        p.parameter.definition_end_point - p.parameter.definition_base_point,
                    ) - angle(
                        p.definition_base_angle_point - p.parameter.definition_base_point,
                    );
                    let base_angle_point = saved
                        .and_then(|record| cache_points(record).get(3).copied())
                        .unwrap_or(p.definition_base_angle_point);
                    let mut cur_value = angle(end - base) - angle(base_angle_point - base);
                    if let Some(value) = override_real(params, &p.angle_name) {
                        cur_value = value;
                    }
                    ParamState {
                        handle: node.expression,
                        node_id: p.parameter.parameter.element.eval.node_id,
                        kind: ParamKind::Rotation {
                            def_value: def_base_angle,
                            cur_value,
                        },
                    }
                }
                DynamicBlockData::FlipParameter(p) => {
                    let saved = self.saved_parameter(insert, p.parameter.parameter.element.eval.node_id);
                    let (base, end) = points(&p.parameter, saved);
                    let mut cur_state = saved.and_then(cache_flip).unwrap_or(0);
                    if let Some(value) = override_int(params, &p.flip_label) {
                        cur_state = value as i16;
                    }
                    ParamState {
                        handle: node.expression,
                        node_id: p.parameter.parameter.element.eval.node_id,
                        kind: ParamKind::Flip {
                            base,
                            end,
                            cur_state,
                        },
                    }
                }
                DynamicBlockData::PointParameter(p) => {
                    let saved = self.saved_parameter(insert, p.parameter.parameter.element.eval.node_id);
                    let def = p.parameter.definition_point;
                    let mut cur = saved
                        .and_then(|record| cache_points(record).first().copied())
                        .unwrap_or(def);
                    if let Some(value) = override_point(params, &p.position_name) {
                        cur = value;
                    }
                    ParamState {
                        handle: node.expression,
                        node_id: p.parameter.parameter.element.eval.node_id,
                        kind: ParamKind::Point { def, cur },
                    }
                }
                DynamicBlockData::XYParameter(p) => {
                    let saved = self.saved_parameter(insert, p.parameter.parameter.element.eval.node_id);
                    let (base, end) = points(&p.parameter, saved);
                    let def_x = p.parameter.definition_end_point.x
                        - p.parameter.definition_base_point.x;
                    let def_y = p.parameter.definition_end_point.y
                        - p.parameter.definition_base_point.y;
                    let mut cur_x = end.x - base.x;
                    let mut cur_y = end.y - base.y;
                    if let Some(value) = override_real(params, &p.x_label) {
                        cur_x = value;
                    }
                    if let Some(value) = override_real(params, &p.y_label) {
                        cur_y = value;
                    }
                    ParamState {
                        handle: node.expression,
                        node_id: p.parameter.parameter.element.eval.node_id,
                        kind: ParamKind::XY {
                            base,
                            def_x,
                            def_y,
                            cur_x,
                            cur_y,
                        },
                    }
                }
                DynamicBlockData::PolarParameter(p) => {
                    let saved = self.saved_parameter(insert, p.parameter.parameter.element.eval.node_id);
                    let (base, end) = points(&p.parameter, saved);
                    let def_vec = p.parameter.definition_end_point
                        - p.parameter.definition_base_point;
                    let cur_vec = end - base;
                    let mut cur_dist = cur_vec.length();
                    let mut cur_angle = angle(cur_vec);
                    if let Some(value) = override_real(params, &p.distance_name) {
                        cur_dist = value;
                    }
                    if let Some(value) = override_real(params, &p.angle_name) {
                        cur_angle = value;
                    }
                    ParamState {
                        handle: node.expression,
                        node_id: p.parameter.parameter.element.eval.node_id,
                        kind: ParamKind::Polar {
                            base,
                            def_dist: def_vec.length(),
                            def_angle: angle(def_vec),
                            cur_dist,
                            cur_angle,
                        },
                    }
                }
                DynamicBlockData::LookupParameter(p) => {
                    let node_id = p.parameter.parameter.element.eval.node_id;
                    let saved = self.saved_parameter(insert, node_id);
                    let mut label = saved.and_then(cache_text);
                    if let Some(text) = override_text(params, &p.lookup_name) {
                        label = Some(text);
                    }
                    ParamState {
                        handle: node.expression,
                        node_id,
                        kind: ParamKind::Lookup {
                            action_node_id: p.index,
                            label,
                        },
                    }
                }
                _ => ParamState {
                    handle: node.expression,
                    node_id: 0,
                    kind: ParamKind::Other,
                },
            };
            result.push(state);
        }
        result
    }
}

// ── parameter state ──────────────────────────────────────────────

struct ParamState {
    handle: Handle,
    /// The parameter's evaluation node id (`element.eval.node_id`), used by
    /// Lookup columns to reference the parameter they drive.
    node_id: i32,
    kind: ParamKind,
}

enum ParamKind {
    Visibility {
        all_blocks: Vec<Handle>,
        states: Vec<BlockVisibilityState>,
        current: String,
    },
    Point {
        def: Vector3,
        cur: Vector3,
    },
    Linear {
        base: Vector3,
        end: Vector3,
        def_value: f64,
        cur_value: f64,
    },
    Rotation {
        def_value: f64,
        cur_value: f64,
    },
    Flip {
        base: Vector3,
        end: Vector3,
        cur_state: i16,
    },
    XY {
        base: Vector3,
        def_x: f64,
        def_y: f64,
        cur_x: f64,
        cur_y: f64,
    },
    Polar {
        base: Vector3,
        def_dist: f64,
        def_angle: f64,
        cur_dist: f64,
        cur_angle: f64,
    },
    Lookup {
        /// Evaluation node id of the Lookup action this parameter selects rows
        /// from (`BlockLookupParameter.index`).
        action_node_id: i32,
        /// Selected text label (saved cache or caller override); `None` falls
        /// back to the table's unmatched/first row at resolution time.
        label: Option<String>,
    },
    Other,
}

fn visibility_state(
    value: &BlockVisibilityParameter,
    doc: &CadDocument,
    insert: Handle,
    params: &[(String, BlockEvalValue)],
) -> ParamState {
    let saved = doc.saved_parameter(insert, value.eval_node_id);
    let default = value
        .states
        .first()
        .map(|state| state.name.clone())
        .unwrap_or_default();
    let mut current = saved.and_then(cache_text).unwrap_or(default);
    if let Some(text) = override_text(params, &value.name) {
        current = text;
    }
    ParamState {
        handle: value.handle,
        node_id: value.eval_node_id,
        kind: ParamKind::Visibility {
            all_blocks: value.all_blocks.clone(),
            states: value.states.clone(),
            current,
        },
    }
}

// ── overrides ────────────────────────────────────────────────────

fn find_override<'a>(
    params: &'a [(String, BlockEvalValue)],
    name: &str,
) -> Option<&'a BlockEvalValue> {
    if name.is_empty() {
        return None;
    }
    params
        .iter()
        .find(|(key, _)| key == name)
        .or_else(|| {
            params
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
        })
        .map(|(_, value)| value)
}

fn override_real(params: &[(String, BlockEvalValue)], name: &str) -> Option<f64> {
    match find_override(params, name)? {
        BlockEvalValue::Real(value) => Some(*value),
        BlockEvalValue::Long(value) => Some(*value as f64),
        BlockEvalValue::Short(value) => Some(*value as f64),
        _ => None,
    }
}

fn override_int(params: &[(String, BlockEvalValue)], name: &str) -> Option<i64> {
    match find_override(params, name)? {
        BlockEvalValue::Short(value) => Some(*value as i64),
        BlockEvalValue::Long(value) => Some(*value as i64),
        BlockEvalValue::Real(value) => Some(*value as i64),
        _ => None,
    }
}

fn override_text(params: &[(String, BlockEvalValue)], name: &str) -> Option<String> {
    match find_override(params, name)? {
        BlockEvalValue::Text(value) => Some(value.clone()),
        _ => None,
    }
}

fn override_point(params: &[(String, BlockEvalValue)], name: &str) -> Option<Vector3> {
    match find_override(params, name)? {
        BlockEvalValue::Point([x, y]) => Some(Vector3::new(*x, *y, 0.0)),
        _ => None,
    }
}

// ── actions ──────────────────────────────────────────────────────

struct ActionNode<'a> {
    handle: Handle,
    name: String,
    deps: Vec<Handle>,
    kind: ActionKind<'a>,
}

enum ActionKind<'a> {
    Move(&'a BlockMoveAction),
    Flip(&'a BlockFlipAction),
    Rotate(&'a BlockBasePointAction),
    Scale(&'a BlockBasePointAction),
    Stretch(&'a BlockStretchAction),
    PolarStretch(&'a BlockPolarStretchAction),
    Array(&'a BlockArrayAction),
    Lookup(&'a BlockLookupAction),
    Unsupported,
}

fn action_name(element_name: &str, fallback: &str) -> String {
    if element_name.is_empty() {
        fallback.to_string()
    } else {
        element_name.to_string()
    }
}

/// Driving sources whose effect is not modeled: constraint-driven parameters
/// (their geometry is maintained by a constraint solver acadrust does not
/// have) and user parameters. Reporting them keeps `is_faithful()` false so
/// the EXPLODE integration falls back to stored geometry.
fn unmodeled_parameter_name(data: &DynamicBlockData) -> Option<String> {
    let (name, fallback) = match data {
        DynamicBlockData::AngularConstraintParameter(p) => {
            (&p.expression_name, "AngularConstraintParameter")
        }
        DynamicBlockData::DiametricConstraintParameter(p) => {
            (&p.expression_name, "DiametricConstraintParameter")
        }
        DynamicBlockData::RadialConstraintParameter(p) => {
            (&p.expression_name, "RadialConstraintParameter")
        }
        DynamicBlockData::AlignedConstraintParameter(p) => {
            (&p.expression_name, "AlignedConstraintParameter")
        }
        DynamicBlockData::LinearConstraintParameter(p) => {
            (&p.expression_name, "LinearConstraintParameter")
        }
        DynamicBlockData::HorizontalConstraintParameter(p) => {
            (&p.expression_name, "HorizontalConstraintParameter")
        }
        DynamicBlockData::VerticalConstraintParameter(p) => {
            (&p.expression_name, "VerticalConstraintParameter")
        }
        DynamicBlockData::UserParameter(p) => {
            (&p.parameter.parameter.element.name, "UserParameter")
        }
        _ => return None,
    };
    Some(action_name(name, fallback))
}

fn collect_actions<'a>(
    graph: &crate::objects::BlockEvaluationGraph,
    objects: &'a HashMap<Handle, ObjectType>,
) -> Vec<ActionNode<'a>> {
    let mut actions = Vec::new();
    for node in &graph.nodes {
        let Some(ObjectType::DynamicBlock(dynamic)) = objects.get(&node.expression) else {
            continue;
        };
        let (deps, kind, name) = match &dynamic.data {
            DynamicBlockData::MoveAction(value) => (
                value.action.dependencies.clone(),
                ActionKind::Move(value),
                action_name(&value.action.element.name, "MoveAction"),
            ),
            DynamicBlockData::FlipAction(value) => (
                value.action.dependencies.clone(),
                ActionKind::Flip(value),
                action_name(&value.action.element.name, "FlipAction"),
            ),
            DynamicBlockData::RotateAction(value) => (
                value.action.action.dependencies.clone(),
                ActionKind::Rotate(value),
                action_name(&value.action.action.element.name, "RotateAction"),
            ),
            DynamicBlockData::ScaleAction(value) => (
                value.action.action.dependencies.clone(),
                ActionKind::Scale(value),
                action_name(&value.action.action.element.name, "ScaleAction"),
            ),
            DynamicBlockData::StretchAction(value) => (
                value.action.dependencies.clone(),
                ActionKind::Stretch(value),
                action_name(&value.action.element.name, "StretchAction"),
            ),
            DynamicBlockData::ArrayAction(value) => (
                value.action.dependencies.clone(),
                ActionKind::Array(value),
                action_name(&value.action.element.name, "ArrayAction"),
            ),
            DynamicBlockData::LookupAction(value) => (
                value.action.dependencies.clone(),
                ActionKind::Lookup(value),
                action_name(&value.action.element.name, "LookupAction"),
            ),
            DynamicBlockData::PolarStretchAction(value) => (
                value.action.dependencies.clone(),
                ActionKind::PolarStretch(value),
                action_name(&value.action.element.name, "PolarStretchAction"),
            ),
            // Unrecognized action nodes (unknown class / proxy) must be
            // reported, not silently skipped: their effect on the geometry
            // is unknown, so the evaluation cannot claim to be faithful.
            DynamicBlockData::Unknown | DynamicBlockData::ProxyNode(_) => (
                Vec::new(),
                ActionKind::Unsupported,
                action_name(&dynamic.dxf_name, "UnsupportedAction"),
            ),
            _ => continue,
        };
        actions.push(ActionNode {
            handle: node.expression,
            name,
            deps,
            kind,
        });
    }
    actions
}

/// Kahn topological sort over action→action dependencies. Returns
/// (execution order, cyclic leftovers); both index into `actions`.
fn order_actions(actions: &[ActionNode<'_>]) -> (Vec<usize>, Vec<usize>) {
    let handles: HashSet<Handle> = actions.iter().map(|action| action.handle).collect();
    let index_of: HashMap<Handle, usize> = actions
        .iter()
        .enumerate()
        .map(|(index, action)| (action.handle, index))
        .collect();
    let mut indegree = vec![0usize; actions.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); actions.len()];
    for (index, action) in actions.iter().enumerate() {
        for dep in &action.deps {
            if handles.contains(dep) {
                if let Some(&source) = index_of.get(dep) {
                    indegree[index] += 1;
                    dependents[source].push(index);
                }
            }
        }
    }
    let mut ready: VecDeque<usize> = (0..actions.len())
        .filter(|&index| indegree[index] == 0)
        .collect();
    let mut ordered = Vec::new();
    while let Some(index) = ready.pop_front() {
        ordered.push(index);
        for &next in &dependents[index] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                ready.push_back(next);
            }
        }
    }
    let cyclic = (0..actions.len())
        .filter(|index| !ordered.contains(index))
        .collect();
    (ordered, cyclic)
}

/// Everything that feeds an action: its recorded dependencies plus the
/// expressions of evaluation-graph nodes reachable by walking edges
/// backwards from the action's node. Real AutoCAD files link the driving
/// parameter through the graph (parameter → grip → action) instead of
/// listing it among the dependencies, which carry grips and the selected
/// entities.
fn driving_handles(
    graph: &crate::objects::BlockEvaluationGraph,
    action: &ActionNode<'_>,
) -> HashSet<Handle> {
    let mut result: HashSet<Handle> = action.deps.iter().copied().collect();
    let Some(start) = graph
        .nodes
        .iter()
        .find(|node| node.expression == action.handle)
        .map(|node| node.id)
    else {
        return result;
    };
    let mut visited: HashSet<i32> = HashSet::from([start]);
    let mut queue: VecDeque<i32> = VecDeque::from([start]);
    while let Some(current) = queue.pop_front() {
        for edge in &graph.edges {
            if edge.destination_node == current && visited.insert(edge.source_node) {
                queue.push_back(edge.source_node);
            }
        }
    }
    for node in &graph.nodes {
        if visited.contains(&node.id) {
            result.insert(node.expression);
        }
    }
    result
}

// ── lookup resolution ────────────────────────────────────────────

/// Resolve a Lookup action: match a row by a lookup parameter's selected label
/// and write the row's numeric output columns into the parameters they
/// reference. Runs before the geometric actions so they observe the propagated
/// values. An unmatched (custom) label keeps the saved parameter values.
fn resolve_lookup(
    action: &ActionNode<'_>,
    lookup: &BlockLookupAction,
    states: &mut [ParamState],
    node_by_id: &HashMap<i32, Handle>,
    report: &mut DynamicEvalReport,
) {
    let name = action.name.clone();
    let width = lookup.column_count as usize;
    let rows = lookup.row_count as usize;
    if width == 0
        || lookup.columns.len() != width
        || lookup.expressions.len() != width.saturating_mul(rows)
    {
        report.unsupported.push(name);
        return;
    }
    let action_node_id = lookup.action.element.eval.node_id;
    let selectors: Vec<(i32, Option<String>)> = states
        .iter()
        .filter_map(|state| match &state.kind {
            ParamKind::Lookup {
                action_node_id: aid,
                label,
            } if *aid == action_node_id => Some((state.node_id, label.clone())),
            _ => None,
        })
        .collect();
    if selectors.is_empty() {
        report.unsupported.push(name);
        return;
    }
    let has_inputs = lookup.columns.iter().any(|column| !column.lookup_property);
    let mut matched: Option<usize> = None;
    for (param_node_id, label) in &selectors {
        let Some(label_col) = lookup
            .columns
            .iter()
            .position(|column| column.node_id == *param_node_id)
        else {
            continue;
        };
        let effective = match label {
            Some(text) => text.clone(),
            None if has_inputs => lookup.columns[label_col].unmatched_name.clone(),
            None => lookup.expressions[label_col].clone(),
        };
        if let Some(row) = lookup
            .expressions
            .chunks_exact(width)
            .position(|cells| cells[label_col] == effective)
        {
            matched = Some(row);
            break;
        }
    }
    let Some(row) = matched else {
        // Custom/unmatched state: the saved parameter values stand.
        report.executed.push(name);
        return;
    };
    let cells = &lookup.expressions[row * width..(row + 1) * width];
    let mut ok = true;
    for (ci, column) in lookup.columns.iter().enumerate() {
        let Some(&target) = node_by_id.get(&column.node_id) else {
            continue;
        };
        let Some(state) = states.iter_mut().find(|state| state.handle == target) else {
            continue;
        };
        if matches!(state.kind, ParamKind::Lookup { .. }) {
            continue;
        }
        let Some(value) = parse_lookup_value(&cells[ci]) else {
            ok = false;
            break;
        };
        if !apply_lookup_value(&mut state.kind, &column.connection_name, value) {
            ok = false;
            break;
        }
    }
    if ok {
        report.executed.push(name);
    } else {
        report.unsupported.push(name);
    }
}

/// Lookup cells store plain numeric text; anything else (an expression) is
/// outside the v4 subset and reported unsupported rather than guessed.
fn parse_lookup_value(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok()
}

/// Write one propagated value into the driven parameter, selecting the axis
/// from the column's `connection_name` (UpdatedX/UpdatedY/UpdatedAngle/...).
fn apply_lookup_value(kind: &mut ParamKind, connection: &str, value: f64) -> bool {
    let axis_x = connection.ends_with('X');
    let axis_y = connection.ends_with('Y');
    let axis_angle = connection.contains("Angle");
    match kind {
        ParamKind::Linear { cur_value, .. } | ParamKind::Rotation { cur_value, .. } => {
            *cur_value = value;
            true
        }
        ParamKind::Point { cur, .. } => {
            if axis_x {
                cur.x = value;
                true
            } else if axis_y {
                cur.y = value;
                true
            } else {
                false
            }
        }
        ParamKind::XY { cur_x, cur_y, .. } => {
            if axis_x {
                *cur_x = value;
                true
            } else if axis_y {
                *cur_y = value;
                true
            } else {
                false
            }
        }
        ParamKind::Polar {
            cur_dist, cur_angle, ..
        } => {
            if axis_angle {
                *cur_angle = value;
            } else {
                *cur_dist = value;
            }
            true
        }
        _ => false,
    }
}

// ── geometry helpers ─────────────────────────────────────────────

/// The action's recorded selection set: dependency handles that name
/// definition entities. AutoCAD stores an action's affected entities among
/// its dependencies (grips and parameters are objects, entities are not);
/// `None` means the file records no entity selection, so the action applies
/// to the whole definition geometry.
fn action_selection(deps: &[Handle], definition: &HashSet<Handle>) -> Option<HashSet<Handle>> {
    let selected: HashSet<Handle> = deps
        .iter()
        .filter(|dep| definition.contains(dep))
        .copied()
        .collect();
    if selected.is_empty() {
        None
    } else {
        Some(selected)
    }
}

/// Apply `apply` to the selected entities, or to all of them when the
/// action records no selection. Selected entities hidden by visibility are
/// simply absent from `entities`, so the action never widens to the whole
/// block just because its selection is currently invisible.
fn for_each_selected(
    entities: &mut [EntityType],
    selection: Option<&HashSet<Handle>>,
    mut apply: impl FnMut(&mut EntityType),
) {
    for entity in entities {
        if selection.map_or(true, |set| set.contains(&entity.common().handle)) {
            apply(entity);
        }
    }
}

/// Absolute grid-cell positions for an array action, derived from its driving
/// parameter and reusing the MINSERT rectangular-grid pattern. An XY parameter
/// yields a 2-D grid (columns along X, rows along Y); a Linear/Polar parameter
/// yields a single row along its direction. Cell counts are
/// `floor(distance / spacing)` (clamped to at least one), matching AutoCAD's
/// baked representations; the grid origin is the parameter base point and the
/// layout follows the sign of the parameter delta. `None` when no usable
/// driver, a degenerate spacing, or an excessive cell count is recorded.
fn array_cells(
    driving: &[&ParamState],
    column_offset: f64,
    row_offset: f64,
) -> Option<Vec<Vector3>> {
    const MAX_ARRAY_CELLS: usize = 1_000_000;
    let col_spacing = column_offset.abs();
    let row_spacing = row_offset.abs();
    let mut cells: Vec<Vector3> = Vec::new();
    for state in driving {
        match &state.kind {
            ParamKind::XY {
                base, cur_x, cur_y, ..
            } => {
                if col_spacing < 1e-12 || row_spacing < 1e-12 {
                    return None;
                }
                let cols = ((cur_x.abs() / col_spacing).floor() as usize).max(1);
                let rows = ((cur_y.abs() / row_spacing).floor() as usize).max(1);
                if cols.saturating_mul(rows) > MAX_ARRAY_CELLS {
                    return None;
                }
                let sx = if *cur_x < 0.0 { -1.0 } else { 1.0 };
                let sy = if *cur_y < 0.0 { -1.0 } else { 1.0 };
                for row in 0..rows {
                    for col in 0..cols {
                        cells.push(
                            *base
                                + Vector3::new(
                                    sx * col as f64 * col_spacing,
                                    sy * row as f64 * row_spacing,
                                    0.0,
                                ),
                        );
                    }
                }
            }
            ParamKind::Linear {
                base, end, cur_value, ..
            } => {
                if col_spacing < 1e-12 {
                    return None;
                }
                let direction = *end - *base;
                let length = direction.length();
                if length < 1e-12 {
                    return None;
                }
                let count = ((cur_value.abs() / col_spacing).floor() as usize).max(1);
                if count > MAX_ARRAY_CELLS {
                    return None;
                }
                let step = direction * (col_spacing / length);
                for index in 0..count {
                    cells.push(*base + step * index as f64);
                }
            }
            ParamKind::Polar {
                base,
                cur_dist,
                cur_angle,
                ..
            } => {
                if col_spacing < 1e-12 {
                    return None;
                }
                let count = ((cur_dist.abs() / col_spacing).floor() as usize).max(1);
                if count > MAX_ARRAY_CELLS {
                    return None;
                }
                let step = polar_vector(col_spacing, *cur_angle);
                for index in 0..count {
                    cells.push(*base + step * index as f64);
                }
            }
            _ => {}
        }
    }
    if cells.is_empty() {
        None
    } else {
        Some(cells)
    }
}

fn is_marker(entity: &EntityType) -> bool {
    matches!(
        entity,
        EntityType::Block(_) | EntityType::BlockEnd(_) | EntityType::Seqend(_)
    ) || matches!(
        entity,
        EntityType::Extended(extended)
            if matches!(extended.data, ExtendedEntityData::DynamicBlock(_))
    )
}

fn polar_vector(distance: f64, angle_rad: f64) -> Vector3 {
    Vector3::new(distance * angle_rad.cos(), distance * angle_rad.sin(), 0.0)
}

/// Net translation an action's driving parameters contribute, with the
/// action's distance multiplier / angle offset applied.
fn translation_delta(driving: &[&ParamState], offsets: &BlockActionOffsets) -> Vector3 {
    let mut delta = Vector3::ZERO;
    for state in driving {
        match &state.kind {
            ParamKind::Point { def, cur } => delta = delta + (*cur - *def),
            ParamKind::Linear {
                base,
                end,
                def_value,
                cur_value,
            } => {
                let direction = *end - *base;
                let length = direction.length();
                if length > 1e-12 {
                    delta = delta + direction * ((cur_value - def_value) / length);
                }
            }
            ParamKind::XY {
                def_x,
                def_y,
                cur_x,
                cur_y,
                ..
            } => delta = delta + Vector3::new(cur_x - def_x, cur_y - def_y, 0.0),
            ParamKind::Polar {
                def_dist,
                def_angle,
                cur_dist,
                cur_angle,
                ..
            } => {
                delta = delta
                    + (polar_vector(*cur_dist, *cur_angle)
                        - polar_vector(*def_dist, *def_angle));
            }
            _ => {}
        }
    }
    // A zero multiplier is the unset default in programmatically built
    // documents; ACAD writes 1.0 for a plain move.
    let multiplier = if offsets.distance_multiplier == 0.0 {
        1.0
    } else {
        offsets.distance_multiplier
    };
    delta = delta * multiplier;
    if offsets.angle_offset != 0.0 {
        let cos = offsets.angle_offset.cos();
        let sin = offsets.angle_offset.sin();
        delta = Vector3::new(
            delta.x * cos - delta.y * sin,
            delta.x * sin + delta.y * cos,
            delta.z,
        );
    }
    delta
}

fn in_frame(frame: &[Vector2], point: Vector3) -> bool {
    point_in_polygon(frame, Vector2::new(point.x, point.y))
}

/// Representative point used by the rigid-move stretch rule.
fn anchor(entity: &EntityType) -> Option<Vector3> {
    match entity {
        EntityType::Point(value) => Some(value.location),
        EntityType::Circle(value) => Some(value.center),
        EntityType::Arc(value) => Some(value.center),
        EntityType::Ellipse(value) => Some(value.center),
        EntityType::Text(value) => Some(value.insertion_point),
        EntityType::MText(value) => Some(value.insertion_point),
        EntityType::Insert(value) => Some(value.insert_point),
        EntityType::Shape(value) => Some(value.insertion_point),
        EntityType::AttributeEntity(value) => Some(value.insertion_point),
        EntityType::AttributeDefinition(value) => Some(value.insertion_point),
        EntityType::Line(value) => Some(value.start),
        EntityType::LwPolyline(value) => value
            .vertices
            .first()
            .map(|vertex| Vector3::new(vertex.location.x, vertex.location.y, 0.0)),
        _ => None,
    }
}

/// Stretch one entity: recorded point indexes move unconditionally; with no
/// indexes, polyline-like vertices are frame-tested individually and other
/// entities move rigidly when their anchor is inside the frame.
fn stretch_entity(entity: &mut EntityType, indexes: &[i32], frame: &[Vector2], delta: Vector3) {
    let delta2 = Vector2::new(delta.x, delta.y);
    match entity {
        EntityType::Line(line) => {
            if indexes.is_empty() {
                if in_frame(frame, line.start) {
                    line.start = line.start + delta;
                }
                if in_frame(frame, line.end) {
                    line.end = line.end + delta;
                }
            } else {
                for &index in indexes {
                    match index {
                        0 => line.start = line.start + delta,
                        1 => line.end = line.end + delta,
                        _ => {}
                    }
                }
            }
        }
        EntityType::LwPolyline(polyline) => {
            if indexes.is_empty() {
                for vertex in &mut polyline.vertices {
                    if in_frame(frame, Vector3::new(vertex.location.x, vertex.location.y, 0.0)) {
                        vertex.location = vertex.location + delta2;
                    }
                }
            } else {
                for &index in indexes {
                    if index >= 0 {
                        if let Some(vertex) = polyline.vertices.get_mut(index as usize) {
                            vertex.location = vertex.location + delta2;
                        }
                    }
                }
            }
        }
        EntityType::Polyline3D(polyline) => {
            if indexes.is_empty() {
                for vertex in &mut polyline.vertices {
                    if in_frame(frame, vertex.position) {
                        vertex.position = vertex.position + delta;
                    }
                }
            } else {
                for &index in indexes {
                    if index >= 0 {
                        if let Some(vertex) = polyline.vertices.get_mut(index as usize) {
                            vertex.position = vertex.position + delta;
                        }
                    }
                }
            }
        }
        EntityType::Polyline2D(polyline) => {
            if indexes.is_empty() {
                for vertex in &mut polyline.vertices {
                    if in_frame(frame, vertex.location) {
                        vertex.location = vertex.location + delta;
                    }
                }
            } else {
                for &index in indexes {
                    if index >= 0 {
                        if let Some(vertex) = polyline.vertices.get_mut(index as usize) {
                            vertex.location = vertex.location + delta;
                        }
                    }
                }
            }
        }
        _ => {
            if let Some(point) = anchor(entity) {
                if in_frame(frame, point) {
                    entity
                        .as_entity_mut()
                        .apply_transform(&Transform::from_translation(delta));
                }
            }
        }
    }
}