//! Frame time bookkeeping. Pure logic, no Windows calls.
//! All timestamps are in 100 ns units.

use std::collections::VecDeque;

pub const SECOND: i64 = 10_000_000;
/// Average and 1% low cover this much history.
const WINDOW: i64 = 10 * SECOND;
/// A gap longer than this is a pause (loading, alt-tab), not a slow frame.
const PAUSE: i64 = 2 * SECOND;
const MAX_FRAMES: usize = 20_000;
const MAX_STREAMS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// DXGI / D3D9 `Present` calls: exactly one event per frame.
    Runtime,
    /// Kernel presents: the only signal for most OpenGL and Vulkan games.
    Kernel,
}

/// Presents from one swap chain (or one window, for kernel events).
struct Stream {
    source: Source,
    key: u64,
    last: i64,
    /// (timestamp, frame time)
    frames: VecDeque<(i64, u32)>,
}

impl Stream {
    fn recent(&self, now: i64) -> usize {
        self.frames
            .iter()
            .rev()
            .take_while(|f| f.0 > now - SECOND)
            .count()
    }
}

#[derive(Debug, PartialEq)]
pub struct Summary {
    pub fps: f64,
    pub frame_ms: f64,
    pub avg: f64,
    pub low1: f64,
}

pub struct Tracker {
    streams: Vec<Stream>,
    scratch: Vec<u32>,
}

impl Tracker {
    pub const fn new() -> Self {
        Self {
            streams: Vec::new(),
            scratch: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.streams.clear();
    }

    pub fn present(&mut self, source: Source, key: u64, time: i64) {
        let found = self
            .streams
            .iter()
            .position(|s| s.source == source && s.key == key);
        let Some(index) = found else {
            if self.streams.len() >= MAX_STREAMS {
                // Games that recreate swap chains leave dead ones behind.
                let oldest = (0..self.streams.len()).min_by_key(|&i| self.streams[i].last);
                self.streams.swap_remove(oldest.unwrap());
            }
            self.streams.push(Stream {
                source,
                key,
                last: time,
                frames: VecDeque::new(),
            });
            return;
        };
        let s = &mut self.streams[index];
        let delta = time - s.last;
        if delta <= 0 {
            return;
        }
        s.last = time;
        if delta > PAUSE {
            s.frames.clear();
            return;
        }
        s.frames.push_back((time, delta as u32));
        while s.frames.len() > MAX_FRAMES || s.frames.front().is_some_and(|f| f.0 < time - WINDOW) {
            s.frames.pop_front();
        }
    }

    /// The stream that is the game: runtime events beat kernel ones, then the
    /// busiest swap chain wins.
    fn active(&self, now: i64) -> Option<&Stream> {
        self.streams
            .iter()
            .filter(|s| !s.frames.is_empty() && now - s.last < PAUSE)
            .max_by_key(|s| (s.source == Source::Runtime, s.recent(now)))
    }

    /// Summarise the active stream and copy its newest frame times (in ms,
    /// oldest first) into `graph`.
    pub fn summary(&mut self, now: i64, graph: &mut Vec<f32>, points: usize) -> Option<Summary> {
        graph.clear();
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        let result = self.active(now).map(|s| {
            let (mut count, mut sum) = (0u32, 0i64);
            for &(t, d) in s.frames.iter().rev() {
                if count > 0 && t <= s.last - SECOND / 2 {
                    break;
                }
                count += 1;
                sum += d as i64;
            }
            let frame = sum as f64 / count as f64;

            let skip = s.frames.len().saturating_sub(points);
            graph.extend(s.frames.iter().skip(skip).map(|f| f.1 as f32 / 10_000.0));

            scratch.extend(s.frames.iter().map(|f| f.1));
            let total: i64 = scratch.iter().map(|&d| d as i64).sum();
            let n = scratch.len();
            let worst = n.div_ceil(100);
            scratch.select_nth_unstable(n - worst);
            let slow: i64 = scratch[n - worst..].iter().map(|&d| d as i64).sum();

            Summary {
                fps: SECOND as f64 / frame,
                frame_ms: frame / 10_000.0,
                avg: SECOND as f64 * n as f64 / total as f64,
                low1: SECOND as f64 * worst as f64 / slow as f64,
            }
        });
        self.scratch = scratch;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(t: &mut Tracker, source: Source, key: u64, start: i64, step: i64, n: i64) -> i64 {
        (0..n).for_each(|i| t.present(source, key, start + i * step));
        start + (n - 1) * step
    }

    #[test]
    fn steady_100_fps() {
        let mut t = Tracker::new();
        let mut g = Vec::new();
        let now = feed(&mut t, Source::Runtime, 1, 1, 100_000, 500);
        let s = t.summary(now, &mut g, 50).unwrap();
        assert!((s.fps - 100.0).abs() < 1e-6);
        assert!((s.frame_ms - 10.0).abs() < 1e-6);
        assert!((s.avg - 100.0).abs() < 1e-6);
        assert!((s.low1 - 100.0).abs() < 1e-6);
        assert_eq!(g.len(), 50);
    }

    #[test]
    fn one_percent_low_is_mean_of_slowest_frames() {
        let mut t = Tracker::new();
        let mut now = 0;
        t.present(Source::Runtime, 1, now);
        for i in 0..200 {
            // 2 of 200 frames take 50 ms
            now += if i % 100 == 50 { 500_000 } else { 100_000 };
            t.present(Source::Runtime, 1, now);
        }
        let s = t.summary(now, &mut Vec::new(), 10).unwrap();
        assert!((s.low1 - 20.0).abs() < 1e-6, "{s:?}");
    }

    #[test]
    fn runtime_beats_kernel_and_busiest_chain_wins() {
        let mut t = Tracker::new();
        feed(&mut t, Source::Kernel, 9, 1, 25_000, 800);
        feed(&mut t, Source::Runtime, 1, 1, 1_000_000, 20);
        let now = feed(&mut t, Source::Runtime, 2, 1, 100_000, 200);
        assert!((t.summary(now, &mut Vec::new(), 1).unwrap().fps - 100.0).abs() < 1e-6);
    }

    #[test]
    fn pauses_are_not_frames_and_idle_streams_expire() {
        let mut t = Tracker::new();
        let end = feed(&mut t, Source::Runtime, 1, 1, 100_000, 100);
        assert!(t.summary(end + 3 * SECOND, &mut Vec::new(), 1).is_none());
        let now = feed(&mut t, Source::Runtime, 1, end + 5 * SECOND, 100_000, 50);
        let s = t.summary(now, &mut Vec::new(), 1).unwrap();
        assert!((s.low1 - 100.0).abs() < 1e-6);
    }

    #[test]
    fn streams_are_bounded() {
        let mut t = Tracker::new();
        (0..100).for_each(|k| t.present(Source::Runtime, k, k as i64));
        assert_eq!(t.streams.len(), MAX_STREAMS);
    }
}
