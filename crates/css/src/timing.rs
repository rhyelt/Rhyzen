//! Animation and transition properties of computed values.

use crate::animation::Timing;
use style::properties::ComputedValues;

pub(crate) fn timing(v: &ComputedValues) -> Option<Timing> {
    let ui = v.get_ui();
    let mut t = Timing::default();
    let transitions = ui.slow_clone_transition_duration();
    for (i, d) in transitions.0.iter().enumerate() {
        if d.seconds() > t.transition {
            t.transition = d.seconds();
            let delays = ui.slow_clone_transition_delay();
            t.transition_delay = delays.0.get(i % delays.0.len().max(1)).map_or(0.0, |d| d.seconds());
        }
    }
    let names = ui.slow_clone_animation_name();
    if let Some(name) = names.0.first().filter(|n| !n.is_none()) {
        t.name = name.as_atom().map(|a| a.to_string()).unwrap_or_default();
        t.duration = format!("{:?}", ui.slow_clone_animation_duration().0.first()).split(|c: char| !c.is_ascii_digit() && c != '.').find_map(|s| s.parse().ok()).unwrap_or(0.0);
        t.delay = ui.slow_clone_animation_delay().0.first().map_or(0.0, |d| d.seconds());
        let count = format!("{:?}", ui.slow_clone_animation_iteration_count().0.first());
        t.iterations = if count.contains("Infinite") || count.contains("inf") {
            f32::INFINITY
        } else {
            count.split(|c: char| !c.is_ascii_digit() && c != '.').find_map(|s| s.parse().ok()).unwrap_or(1.0)
        };
        t.alternate = format!("{:?}", ui.slow_clone_animation_direction().0.first()).contains("Alternate");
        let fill = format!("{:?}", ui.slow_clone_animation_fill_mode().0.first());
        t.forwards = fill.contains("Forwards") || fill.contains("Both");
        t.linear = format!("{:?}", ui.slow_clone_animation_timing_function().0.first()).contains("Linear");
    }
    (t.transition > 0.0 || !t.name.is_empty()).then_some(t)
}
