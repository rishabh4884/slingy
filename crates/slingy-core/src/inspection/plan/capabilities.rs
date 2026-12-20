//! Project a selected task's hardware requests and tool requirements without
//! assuming a capability exists or that the task has permission to use it.
use super::Report;
use crate::inspection::Origin;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Hardware,
    Tool,
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    Required,
    Preferred,
}

#[derive(Debug, Serialize)]
pub struct Capability {
    pub component: String,
    pub kind: CapabilityKind,
    pub capability: String,
    pub requirement: Requirement,
    pub status: &'static str,
}

// A tool may require an encoder feature. That alone requests no device access.
pub(super) fn hardware(items: &[Capability]) -> impl Iterator<Item = (&'static str, &str)> {
    items
        .iter()
        .filter(|item| item.kind == CapabilityKind::Hardware)
        .map(|item| {
            let relation = match item.requirement {
                Requirement::Required => "requires",
                Requirement::Preferred => "prefers",
            };
            (relation, item.component.as_str())
        })
}

pub(super) fn inventory(report: &mut Report, selected: &str) -> Vec<Capability> {
    let task = report
        .declarations
        .iter()
        .find(|d| d.name == selected)
        .expect("selected task");
    // Identify shared requests by declaration ID. Different devices may have
    // identical capability labels, including labels withheld from the report.
    let required: BTreeSet<_> = task
        .references
        .iter()
        .filter(|edge| edge.relation == "requires")
        .map(|edge| edge.name.as_str())
        .collect();
    let mut devices = BTreeMap::new();
    let mut items = Vec::new();
    for item in &report.declarations {
        let Some(label) = &item.capability else {
            continue;
        };
        match item.kind.as_str() {
            "hardware" => {
                devices.insert(&item.name, label);
            }
            "tool" => items.push(Capability {
                component: item.name.clone(),
                kind: CapabilityKind::Tool,
                capability: label.clone(),
                requirement: Requirement::Required,
                status: "unverified",
            }),
            _ => {}
        }
    }
    let mut overlaps = Vec::new();
    for edge in &task.references {
        let requirement = match edge.relation.as_str() {
            "requires" => Requirement::Required,
            "prefers" if required.contains(edge.name.as_str()) => {
                overlaps.push((edge.name.clone(), edge.line, edge.column));
                continue;
            }
            "prefers" => Requirement::Preferred,
            _ => continue,
        };
        items.push(Capability {
            component: edge.name.clone(),
            kind: CapabilityKind::Hardware,
            capability: devices[&edge.name].clone(),
            requirement,
            status: "unverified",
        });
    }
    // Keep mandatory checks ahead of preferences in the bounded diagnosis.
    items.sort_by_key(|item| item.requirement == Requirement::Preferred);
    let file = task.origin.file.clone();
    for (name, line, column) in overlaps {
        report.gap(
            "device_priority_overlap",
            Origin {
                file: file.clone(),
                line,
                column,
            },
            format!(
                "@{selected} both requires and prefers @{name}. The requirement takes priority"
            ),
        );
    }
    items
}
