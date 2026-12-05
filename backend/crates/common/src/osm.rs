//! Which OpenStreetMap ways count as roads a car can drive.

use std::collections::HashMap;

pub const DRIVABLE: &[&str] = &[
    "motorway", "motorway_link", "trunk", "trunk_link", "primary", "primary_link",
    "secondary", "secondary_link", "tertiary", "tertiary_link", "unclassified",
    "residential", "living_street", "service", "track", "road",
];

pub fn is_drivable(tags: &HashMap<&str, &str>) -> bool {
    let Some(hw) = tags.get("highway") else { return false };
    if !DRIVABLE.contains(hw) {
        return false;
    }
    if matches!(tags.get("area"), Some(&"yes")) {
        return false;
    }
    if matches!(tags.get("access"), Some(&"no") | Some(&"private"))
        || matches!(tags.get("motor_vehicle"), Some(&"no"))
        || matches!(tags.get("motorcar"), Some(&"no"))
    {
        return false;
    }
    if *hw == "service" && matches!(tags.get("service"), Some(&"parking_aisle") | Some(&"driveway") | Some(&"drive-through")) {
        return false;
    }
    true
}
