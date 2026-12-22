//! Small models and traces for the matcher tests, written as lists of paths.
#![allow(dead_code)] // each test binary uses its own share

use svxprobe_matcher::{run_match, MatchOptions, MatchReport};
use svxprobe_model::{Design, WaveSignalRef};
use svxprobe_wave::WaveVar;

/// A model from `(kind, path)` pairs, parents first.
pub fn model(nodes: &[(&str, &str)]) -> Design {
    // The nearest scope that is a node: a procedural block is none.
    let id_of = |path: &str| {
        std::iter::successors(Some(path), |p| p.rsplit_once('.').map(|(up, _)| up))
            .find_map(|p| nodes.iter().position(|&(_, at)| at == p))
    };
    let nodes: Vec<String> = nodes
        .iter()
        .enumerate()
        .map(|(id, (kind, path))| {
            let (parent, name) = path.rsplit_once('.').unwrap_or(("", path));
            let parent = id_of(parent).map_or("null".to_string(), |p| p.to_string());
            format!(
                r#"{{"id":{id},"kind":"{kind}","name":"{name}","path":"{path}","parent":{parent},"symbol_key":"{path}"}}"#
            )
        })
        .collect();
    let doc = format!(
        r#"{{"schema_version":1,"design":"top","files":[],"nodes":[{}]}}"#,
        nodes.join(",")
    );
    svxprobe_ingest::from_slice(doc.as_bytes()).unwrap()
}

/// Trace signals whose `var_ref` is their position in `names`.
pub fn signals(names: &[&str]) -> Vec<WaveVar> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| WaveVar {
            var_ref: i as u32,
            signal_ref: i as u32,
            full_name: name.to_string(),
            is_parameter: false,
        })
        .collect()
}

/// [`signals`] with every name under `tb.dut`.
pub fn trace(names: &[&str]) -> Vec<WaveVar> {
    let mut signals = signals(names);
    for s in &mut signals {
        s.full_name.insert_str(0, "tb.dut.");
    }
    signals
}

pub fn run(design: &mut Design, signals: &[WaveVar]) -> MatchReport {
    let opts = MatchOptions {
        excluded_scopes: vec!["tb".into()],
        anchor: Some(vec!["tb".into(), "dut".into()]),
    };
    run_match(design, signals, &opts)
}

/// Path of the node each of `names` is linked to, `None` if it is not.
pub fn links(design: &Design, names: &[&str]) -> Vec<Option<String>> {
    (0..names.len() as u64)
        .map(|i| {
            let id = design.wave_index.node_of(WaveSignalRef(i))?;
            Some(design.node(id)?.path.clone())
        })
        .collect()
}

/// Match `names` in both orders, assert that the order does not matter, and return
/// the links in the order of `names`.
pub fn link(nodes: &[(&str, &str)], names: &[&str]) -> (Vec<Option<String>>, MatchReport) {
    let mut forward = model(nodes);
    let report = run(&mut forward, &trace(names));
    let got = links(&forward, names);

    let reversed: Vec<&str> = names.iter().rev().copied().collect();
    let mut backward = model(nodes);
    run(&mut backward, &trace(&reversed));
    let mut back = links(&backward, &reversed);
    back.reverse();
    assert_eq!(got, back, "links depend on the signal order");
    (got, report)
}

pub fn to(path: &str) -> Option<String> {
    Some(path.to_string())
}
