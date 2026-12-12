//! Replay a fixed provider stream without a clock, network, or window.
use super::{diff, preview_due, prompts};
use std::time::{Duration, Instant};

fn sample(lines: usize) -> (String, String) {
    let original: String =
        (0..lines).map(|i| format!("Draft {i}: Rhyan sent teh café notes to team {i}. ✨\n")).collect();
    let revised = original.replace("teh", "the");
    (original, revised)
}

fn replay(original: &str, revised: &str, mut frame: impl FnMut(&str)) {
    let mut raw = String::new();
    let mut last = None;
    for (i, delta) in revised.split_inclusive(' ').enumerate() {
        raw.push_str(delta);
        if preview_due(&mut last, Duration::from_millis(i as u64 * 10)) {
            frame(&prompts::clean_partial(original, &raw));
        }
    }
    assert_eq!(prompts::clean_output(original, &raw), revised);
}

#[test]
fn cached_frames_match_fresh_diffs_including_pending_text() {
    let (original, revised) = sample(6);
    let preview = diff::StreamPreview::new(&original);
    let compare = |partial: &str| assert_eq!(preview.view(partial), diff::stream_view(&original, partial));
    compare("");
    compare("unrelated");
    let mut frames = 0;
    replay(&original, &revised, |partial| {
        compare(partial);
        frames += 1;
    });
    assert!(frames > 1);
    assert_eq!(preview.view("Draft ").pending, original.strip_prefix("Draft ").unwrap());
    compare(&revised);
    assert_eq!(diff::apply(&diff::diff(&original, &revised), &Default::default()), revised);
}

// cargo test --release -p supereditr-core --lib preview_equivalence -- --ignored --nocapture
#[test]
#[ignore = "compare every frame of a long stream outside the fast suite"]
fn preview_equivalence() {
    for lines in [8, 100] {
        let (original, revised) = sample(lines);
        let mut frames = 0;
        let preview = diff::StreamPreview::new(&original);
        replay(&original, &revised, |partial| {
            assert_eq!(preview.view(partial), diff::stream_view(&original, partial));
            frames += 1;
        });
        eprintln!(
            "{} bytes, {frames} frames, {} source bytes tokenized afresh",
            original.len(),
            original.len() * frames
        );
        assert!(frames > 1);
    }
}

// cargo test --release -p supereditr-core --lib preview_cost -- --ignored --nocapture
#[test]
#[ignore = "manual timing comparison, no wall-clock threshold in CI"]
fn preview_cost() {
    use std::hint::black_box;
    for lines in [8, 100] {
        let (original, revised) = sample(lines);
        let measure = |cached: bool| {
            let start = Instant::now();
            let mut preview = None;
            replay(&original, &revised, |partial| {
                black_box(if cached {
                    preview.get_or_insert_with(|| diff::StreamPreview::new(&original)).view(partial)
                } else {
                    diff::stream_view(&original, partial)
                });
            });
            start.elapsed()
        };
        let mut fresh = Vec::new();
        let mut reused = Vec::new();
        for i in 0..7 {
            if i % 2 == 0 {
                fresh.push(measure(false));
                reused.push(measure(true));
            } else {
                reused.push(measure(true));
                fresh.push(measure(false));
            }
        }
        fresh.sort();
        reused.sort();
        eprintln!("{} bytes, median of 7 runs: fresh {:?}, reused {:?}", original.len(), fresh[3], reused[3]);
    }
}
