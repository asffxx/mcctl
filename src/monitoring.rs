//! Performance monitoring: process CPU from /proc, TPS from the server
//! console, and one-line text sparklines.
use std::time::Instant;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    /// Process CPU in percent (100 = one full core).
    pub cpu: f32,
    /// Resident memory in KiB.
    pub rss_kb: u64,
    /// Ticks per second from the server, when it reports them.
    pub tps: Option<f32>,
}

/// utime + stime in clock ticks from `/proc/<pid>/stat`.
#[cfg(unix)]
pub fn parse_stat_ticks(stat: &str) -> Option<u64> {
    // The comm field can contain spaces and parentheses; fields follow ")".
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // state is field 3, utime/stime are fields 14/15 overall -> 11/12 here.
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some(utime + stime)
}

/// CPU percent for a pid between two samples (Linux USER_HZ is 100).
#[cfg(unix)]
pub fn cpu_percent(pid: u32, previous: Option<(u64, Instant)>) -> Option<(f32, (u64, Instant))> {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    let ticks = parse_stat_ticks(&stat)?;
    let now = Instant::now();
    let cpu = match previous {
        Some((prev_ticks, prev_at)) => {
            let elapsed = now.duration_since(prev_at).as_secs_f64();
            if elapsed > 0.0 {
                (ticks.saturating_sub(prev_ticks)) as f64 / 100.0 / elapsed * 100.0
            } else {
                0.0
            }
        }
        None => 0.0,
    };
    Some((cpu as f32, (ticks, now)))
}

#[cfg(not(unix))]
pub fn cpu_percent(_pid: u32, _previous: Option<(u64, Instant)>) -> Option<(f32, (u64, Instant))> {
    None
}

/// Drop Minecraft colour codes (§a, §c ... together with the letter).
fn strip_colors(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// Ticks per second from a `/tps` reply (Paper/Purpur or Forge).
pub fn parse_tps(output: &str) -> Option<f32> {
    let text = strip_colors(output);
    // Paper/Purpur: "TPS from last 1m, 5m, 15m: 19.98, 20.0, 20.0"
    if let Some(rest) = text.split("TPS from last").nth(1)
        && let Some(values) = rest.split(':').nth(1)
        && let Some(first) = values.split(',').next()
        && let Ok(tps) = first.trim().trim_start_matches('*').parse::<f32>()
    {
        return Some(tps);
    }
    // Forge: "Overall: Mean tick time: 1.2 ms. Mean TPS: 20.000"
    if let Some(rest) = text.split("Mean TPS:").nth(1)
        && let Some(first) = rest.split_whitespace().next()
        && let Ok(tps) = first.trim_end_matches(',').parse::<f32>()
    {
        return Some(tps);
    }
    None
}

/// One-line sparkline with block glyphs. `max <= 0` scales to the peak.
pub fn sparkline(values: &[f32], width: usize, max: f32) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let tail: Vec<f32> = values
        .iter()
        .skip(values.len().saturating_sub(width))
        .copied()
        .collect();
    let peak = if max > 0.0 {
        max
    } else {
        tail.iter().copied().fold(0.0, f32::max)
    };
    if tail.is_empty() || peak <= 0.0 {
        return String::new();
    }
    tail.iter()
        .map(|v| {
            let level = ((v / peak).clamp(0.0, 1.0) * 7.0).round() as usize;
            BARS[level.min(7)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn stat_ticks_survive_spaces_in_the_command_name() {
        // state, ppid, ... utime=100 (field 14), stime=50 (field 15).
        let stat = "4242 (java server) S 1 1 1 0 -1 0 0 0 0 0 100 50 0 0 20 0";
        assert_eq!(parse_stat_ticks(stat), Some(150));
        assert_eq!(parse_stat_ticks("garbage"), None);
    }

    #[test]
    fn tps_is_parsed_from_supported_servers() {
        assert_eq!(
            parse_tps("TPS from last 1m, 5m, 15m: §a20.0§r, §a20.0§r, §a20.0§r"),
            Some(20.0)
        );
        assert_eq!(
            parse_tps("TPS from last 1m, 5m, 15m: §c*12.3, §c*15.0, §c*17.5"),
            Some(12.3)
        );
        assert_eq!(
            parse_tps("Overall: Mean tick time: 2.1 ms. Mean TPS: 19.5"),
            Some(19.5)
        );
        assert_eq!(parse_tps("Unknown command"), None);
        assert_eq!(parse_tps(""), None);
    }

    #[test]
    fn sparkline_caps_width_and_scales() {
        let values: Vec<f32> = (0..10).map(|i| i as f32).collect();
        let line = sparkline(&values, 5, 0.0);
        assert_eq!(line.chars().count(), 5, "width caps the output");
        assert_eq!(line.chars().last().unwrap(), '█', "peak is the max bar");
        let flat = sparkline(&[0.0, 50.0, 100.0], 10, 100.0);
        assert_eq!(flat.chars().next().unwrap(), '▁');
        assert_eq!(flat.chars().last().unwrap(), '█');
        assert_eq!(sparkline(&[], 10, 0.0), "");
    }
}
