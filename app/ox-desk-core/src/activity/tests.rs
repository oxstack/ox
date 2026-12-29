use super::*;

type Raster = [[Option<Ink>; GRID.0 as usize]; GRID.1 as usize];

const SEEDS: [u64; 4] = [0, 1, 0xdead_beef, 0x0123_4567_89ab_cdef];

/// Paint rectangles into cells, last on top, checking every rectangle is on the grid.
fn paint(draw: impl FnOnce(&mut dyn FnMut(i32, i32, i32, i32, Ink))) -> (Raster, usize) {
    let mut cells = [[None; GRID.0 as usize]; GRID.1 as usize];
    let mut count = 0;
    draw(&mut |x, y, w, h, ink| {
        count += 1;
        assert!(
            x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= GRID.0 && y + h <= GRID.1,
            "off the grid: {x},{y} {w}x{h}"
        );
        for row in &mut cells[y as usize..(y + h) as usize] {
            for cell in &mut row[x as usize..(x + w) as usize] {
                *cell = Some(ink);
            }
        }
    });
    (cells, count)
}

/// Cells whose ink differs between two frames.
fn changed(a: &Raster, b: &Raster) -> usize {
    a.iter()
        .flatten()
        .zip(b.iter().flatten())
        .filter(|(a, b)| a != b)
        .count()
}

fn frame(stage: &Stage) -> Raster {
    paint(|r| stage.draw(&mut |x, y, w, h, ink| r(x, y, w, h, ink))).0
}

/// A stage playing `act` from its first tick.
fn playing(scene: Scene, act: Act, seed: u64) -> Stage {
    let order = scene.acts().iter().position(|a| *a == act).expect("act") as u8;
    let mut stage = Stage::new(scene, seed);
    stage.show = Show::new(scene, order, &mut stage.rng);
    stage
}

fn every_act() -> impl Iterator<Item = (Scene, Act)> {
    Scene::ALL
        .into_iter()
        .filter(|scene| scene.painted_by_stage())
        .flat_map(|scene| scene.acts().iter().map(move |act| (scene, *act)))
}

fn command(command: &str, status: &str) -> Item {
    Item::CommandExecution {
        cwd: None,
        command: command.into(),
        status: status.into(),
        aggregated_output: None,
        exit_code: None,
    }
}

fn tool(tool: &str) -> Item {
    Item::ToolCall {
        status: "running".into(),
        tool: tool.into(),
    }
}

#[test]
fn a_live_item_picks_the_scene_that_says_what_is_happening() {
    for (name, scene) in [
        ("Read", Scene::Reading),
        ("Glob", Scene::Reading),
        ("Grep", Scene::Reading),
        ("MultiEdit", Scene::Building),
        ("apply_patch", Scene::Building),
        ("WebFetch", Scene::Web),
        ("web_search", Scene::Web),
        ("Workflow", Scene::Worker),
        ("spawn_agent", Scene::Worker),
        ("start_ox_worker", Scene::Worker),
        ("mcp__ox_workers__steer_ox_worker", Scene::Worker),
        ("recall_ox_memory", Scene::Memory),
        ("mcp__ox_workers__save_ox_memory", Scene::Memory),
        ("ask_ox_antigravity", Scene::Review),
        ("mcp__ox_workers__ask_ox_antigravity", Scene::Review),
        ("SomethingNew", Scene::Tool),
    ] {
        assert_eq!(Scene::for_item(Some(&tool(name))), scene, "{name}");
    }
    for (text, scene) in [
        ("ls -la", Scene::Reading),
        ("/bin/bash -lc \"rg -n Scene desktop\"", Scene::Reading),
        ("cat Cargo.toml | head", Scene::Reading),
        ("cargo build --release", Scene::Terminal),
        ("git status", Scene::Terminal),
        (
            "cd desktop && RUSTFLAGS=-Dwarnings cargo clippy",
            Scene::Terminal,
        ),
        ("cd src && ls", Scene::Reading),
        ("cargo test -q -p ox-desktop", Scene::Testing),
        ("cd desktop && cargo nextest run", Scene::Testing),
        ("bash -lc 'python -m pytest -x'", Scene::Testing),
        ("pnpm run test", Scene::Testing),
        ("yarn test --watch=false", Scene::Testing),
        ("go test ./...", Scene::Testing),
        ("make test", Scene::Testing),
        ("just test", Scene::Testing),
        ("curl -s https://example.com", Scene::Web),
        ("git push origin main", Scene::Shipping),
        ("gh pr create --fill", Scene::Shipping),
        ("ox memory brief", Scene::Memory),
        ("", Scene::Terminal),
    ] {
        assert_eq!(
            Scene::for_item(Some(&command(text, "inProgress"))),
            scene,
            "{text}"
        );
    }
    // A word that merely contains a runner name is not a test run.
    assert_eq!(for_command("cat tests/go.md"), Scene::Reading);
    assert_eq!(for_command("echo cargo testing"), Scene::Terminal);
}

#[test]
fn other_items_keep_their_scene_and_finished_tools_fall_back_to_thinking() {
    let change = |status: &str| Item::FileChange {
        status: status.into(),
        changes: vec![],
    };
    let worker = Item::AgentOperation {
        tool: "explore".into(),
        status: "in_progress".into(),
        sender_thread_id: "a".into(),
        receiver_thread_ids: vec![],
    };
    let search = Item::WebSearch { query: "ox".into() };
    let message = Item::AgentMessage {
        text: "hi".into(),
        is_update: false,
    };
    let reasoning = Item::Reasoning { summary: vec![] };
    let mcp = Item::McpToolCall {
        status: "started".into(),
        server: "docs".into(),
        tool: "lookup".into(),
    };
    assert_eq!(
        Scene::for_item(Some(&change("inProgress"))),
        Scene::Building
    );
    assert_eq!(Scene::for_item(Some(&worker)), Scene::Worker);
    assert_eq!(Scene::for_item(Some(&search)), Scene::Web);
    assert_eq!(Scene::for_item(Some(&message)), Scene::Typing);
    assert_eq!(Scene::for_item(Some(&reasoning)), Scene::Thinking);
    assert_eq!(Scene::for_item(Some(&mcp)), Scene::Tool);
    assert_eq!(Scene::for_item(Some(&change("completed"))), Scene::Thinking);
    assert_eq!(
        Scene::for_item(Some(&command("cargo test", "completed"))),
        Scene::Thinking
    );
    assert_eq!(Scene::for_item(None), Scene::Thinking);
}

#[test]
fn every_state_has_its_own_fitting_acts_and_the_main_ones_vary() {
    let mut seen: Vec<Act> = Vec::new();
    for scene in Scene::ALL {
        let acts = scene.acts();
        assert!(!acts.is_empty(), "{scene:?}");
        for act in acts.iter().filter(|act| **act != Act::Own) {
            assert!(!seen.contains(act), "{act:?} belongs to two scenes");
            seen.push(*act);
        }
        let varied = matches!(
            scene,
            Scene::Thinking
                | Scene::Typing
                | Scene::Reading
                | Scene::Building
                | Scene::Terminal
                | Scene::Testing
                | Scene::Worker
                | Scene::Waiting
                | Scene::Done
                | Scene::GameOver
        );
        if varied {
            assert!(acts.len() >= 2, "{scene:?} has a single act");
        }
        assert!(!scene.label().is_empty());
    }
    // The games the user knows stay in the thinking rotation, and a click opens them.
    for (act, game) in [
        (Act::Snake, CartridgeGame::Snake),
        (Act::Invaders, CartridgeGame::Invaders),
        (Act::Breakout, CartridgeGame::Breakout),
        (Act::Pong, CartridgeGame::Pong),
    ] {
        assert!(Scene::Thinking.acts().contains(&act));
        assert_eq!(act.cartridge(), game);
    }
    for act in [Act::Bubble, Act::Bulb, Act::Ponder] {
        assert!(Scene::Thinking.acts().contains(&act));
    }
}

#[test]
fn only_the_finales_are_one_shot_and_waiting_only_blinks() {
    for scene in Scene::ALL {
        let finale = scene.is_success() || matches!(scene, Scene::GameOver | Scene::Stopped);
        assert_eq!(scene.one_shot().is_some(), finale, "{scene:?}");
    }
    assert_eq!(Scene::Waiting.tick_ms(), 500);
    assert_eq!(Scene::Thinking.tick_ms(), 125);
}

#[test]
fn every_frame_of_every_act_stays_on_the_grid_and_is_a_handful_of_quads() {
    for (scene, act) in every_act() {
        for seed in SEEDS {
            let mut stage = playing(scene, act, seed);
            for _ in 0..1500 {
                let (_, count) = paint(|r| stage.show.draw(&mut clip(r, 0, GRID.0)));
                assert!(count <= 32, "{scene:?} {act:?} draws {count} rects");
                if act != Act::StopSign {
                    assert!(count > 0, "{scene:?} {act:?} draws nothing");
                }
                stage.show.step(&mut stage.rng);
            }
        }
    }
    // With rotation and sweeps, a frame holds at most two acts and the sweep bar.
    for scene in Scene::ALL {
        let mut stage = Stage::new(scene, 7);
        for _ in 0..3000 {
            let (_, count) = paint(|r| stage.draw(&mut |x, y, w, h, ink| r(x, y, w, h, ink)));
            assert!(count <= 65, "{scene:?} draws {count} rects");
            stage.step();
        }
    }
    for frame in 0..=u8::MAX {
        let (_, count) = paint(|r| draw_one_up(frame, &mut |x, y, w, h, i| r(x, y, w, h, i)));
        assert!(count > 0 && count <= 16, "1UP draws {count} rects");
    }
}

#[test]
fn a_finale_shows_what_the_turn_finished_and_claims_nothing_it_cannot_prove() {
    let ran = |text: &str, status: &str, exit: Option<i32>| Item::CommandExecution {
        cwd: None,
        command: text.into(),
        status: status.into(),
        aggregated_output: None,
        exit_code: exit,
    };
    let agent = |tool: &str, status: &str| Item::AgentOperation {
        tool: tool.into(),
        status: status.into(),
        sender_thread_id: "a".into(),
        receiver_thread_ids: vec!["b".into()],
    };
    // Oldest first, as they happened.
    let finale = |items: &[Item]| finished(items.iter().rev());
    let pass = ran("cargo test -q 2>&1", "completed", Some(0));
    let fail = ran("cargo test -q", "failed", Some(101));
    assert_eq!(finale(&[]), Scene::Done);
    assert_eq!(finale(&[fail.clone(), pass.clone()]), Scene::Cleared);
    assert_eq!(finale(&[pass.clone(), fail.clone()]), Scene::Done);
    // Claude reports success without an exit code.
    assert_eq!(
        finale(&[ran("cd app && cargo test", "completed", None)]),
        Scene::Cleared
    );
    for hidden in [
        "cargo test 2>&1 | tail -20",
        "cargo test || true",
        "cargo test; date",
        "cargo test &",
        "cargo test & wait",
        "cargo test\necho done",
    ] {
        let run = ran(hidden, "completed", Some(0));
        assert_eq!(finale(&[pass.clone(), run]), Scene::Done, "{hidden}");
    }
    assert_eq!(
        finale(&[pass.clone(), ran("git push", "completed", Some(0))]),
        Scene::Shipped
    );
    assert_eq!(
        finale(&[pass.clone(), ran("git push", "failed", Some(1))]),
        Scene::Cleared
    );
    // One command that did both, and one whose words only mention it.
    for (text, scene) in [
        ("cargo test && git push", Scene::Shipped),
        (
            "git commit -m \"make test faster; again\" && git push",
            Scene::Shipped,
        ),
        ("/bin/bash -lc 'cd app && cargo test'", Scene::Cleared),
        (
            "RUST_LOG=off timeout 600 cargo +nightly test > log 2>&1",
            Scene::Cleared,
        ),
        ("python3 -m pytest -n 4", Scene::Cleared),
        ("make -C app build test", Scene::Cleared),
        ("npm run test", Scene::Cleared),
        ("cargo nextest run", Scene::Cleared),
        ("git -C app push -u origin work", Scene::Shipped),
        ("gh pr create --fill", Scene::Shipped),
        ("git commit -m \"make test faster\"", Scene::Done),
        ("echo git push", Scene::Done),
        ("rg 'cargo test' docs", Scene::Done),
        ("cargo test --no-run", Scene::Done),
        ("cargo test -- --list", Scene::Done),
        ("cargo nextest list", Scene::Done),
        ("pytest --collect-only", Scene::Done),
        ("make -n test", Scene::Done),
        ("npm test --if-present", Scene::Done),
        ("git push --dry-run", Scene::Done),
        ("git push -n", Scene::Done),
        ("bash -lc 'cargo test | tail'", Scene::Done),
        ("echo \"$(cargo test)\"", Scene::Done),
    ] {
        assert_eq!(finale(&[ran(text, "completed", Some(0))]), scene, "{text}");
    }
    // Talking about tests afterwards does not take the pass back.
    let commit = ran("git commit -m 'make test faster'", "completed", Some(0));
    assert_eq!(finale(&[pass.clone(), commit]), Scene::Cleared);
    let background = ran("cargo test", "background", None);
    assert_eq!(finale(&[pass.clone(), background]), Scene::Done);

    assert_eq!(finale(&[agent("Review", "completed")]), Scene::Reunited);
    for call in [
        "spawnAgent",
        "sendInput",
        "resumeAgent",
        "closeAgent",
        "sendMessage",
        "followupTask",
        "interruptAgent",
        "listAgents",
        "wait",
    ] {
        assert_eq!(finale(&[agent(call, "completed")]), Scene::Done, "{call}");
    }
    assert_eq!(finale(&[agent("Review", "failed")]), Scene::Done);
}

#[test]
fn a_claude_command_left_in_the_background_proves_nothing() {
    use crate::claude::{Decoder, Event};
    use serde_json::json;
    const STARTED: &str = "Command running in background with ID: b1. Output is being written.";
    let details = json!({"stdout":"","stderr":"","interrupted":false,"backgroundTaskId":"b1"});
    let row = |results: usize, output: &str| {
        let content: Vec<_> = (0..results)
            .map(|n| json!({"type":"tool_result","tool_use_id":format!("t{n}"),"content":output}))
            .collect();
        json!({"type":"user","uuid":"u","session_id":"s","message":{"content":content}})
    };
    for (input, results, output, result, status, scene) in [
        (
            json!({}),
            1,
            "ok",
            json!({"stdout":"ok"}),
            "completed",
            Scene::Cleared,
        ),
        // The agent asked for it, a timeout or the user did it, or the details are missing.
        (
            json!({"run_in_background":true}),
            1,
            STARTED,
            details.clone(),
            "background",
            Scene::Done,
        ),
        (json!({}), 1, STARTED, details, "background", Scene::Done),
        (
            json!({}),
            2,
            STARTED,
            json!(null),
            "background",
            Scene::Done,
        ),
    ] {
        let mut decoder = Decoder::default();
        let calls: Vec<_> = (0..results)
            .map(|n| {
                let mut input = input.clone();
                input["command"] = json!("cargo test");
                json!({"type":"tool_use","id":format!("t{n}"),"name":"Bash","input":input})
            })
            .collect();
        decoder
            .decode_value(json!({"type":"assistant","uuid":"a","session_id":"s",
                "message":{"id":"m","content":calls}}))
            .unwrap();
        let mut answer = row(results, output);
        answer["tool_use_result"] = result;
        let items: Vec<Item> = decoder
            .decode_value(answer)
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                // Settled, so the transcript card does not keep running.
                Event::Item {
                    item,
                    completed: true,
                    ..
                } => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(items.len(), results);
        for item in &items {
            assert!(
                matches!(item, Item::CommandExecution { status: s, .. } if s == status),
                "{item:?}"
            );
        }
        assert_eq!(finished(items.iter().rev()), scene);
    }
}

#[test]
fn a_seed_always_plays_the_same_show_and_seeds_differ() {
    for scene in Scene::ALL.into_iter().filter(|s| s.painted_by_stage()) {
        let mut a = Stage::new(scene, 42);
        let mut b = Stage::new(scene, 42);
        let mut c = Stage::new(scene, 43);
        let mut differed = false;
        for _ in 0..2000 {
            assert_eq!(a, b);
            assert_eq!(frame(&a), frame(&b));
            differed |= frame(&a) != frame(&c);
            a.step();
            b.step();
            c.step();
        }
        if scene.acts().len() > 1 {
            assert!(differed, "{scene:?} ignores its seed");
        }
    }
    // The same thread and turn always give the same seed.
    let a = seed("thread-1", "turn-1");
    assert_eq!(a, seed("thread-1", "turn-1"));
    assert_ne!(a, seed("thread-1", "turn-2"));
    assert_ne!(seed("ab", "c"), seed("a", "bc"));
    // Different turns start on different acts.
    let starts: Vec<Act> = (0..7)
        .map(|n| Stage::new(Scene::Thinking, n).act())
        .collect();
    for act in Scene::Thinking.acts() {
        assert!(starts.contains(act), "{act:?} is never a first act");
    }
}

#[test]
fn snake_moves_one_cell_per_tick_and_stays_in_one_piece() {
    let (w, h) = sims::Snake::board();
    let near = |(ax, ay): (i32, i32), (bx, by): (i32, i32)| {
        let dx = (ax - bx).rem_euclid(w);
        let dy = (ay - by).rem_euclid(h);
        matches!((dx.min(w - dx), dy.min(h - dy)), (1, 0) | (0, 1))
    };
    for seed in SEEDS {
        let mut stage = playing(Scene::Thinking, Act::Snake, seed);
        let mut moves = 0;
        let mut longest = 0;
        for tick in 0..6000 {
            let Sim::Snake(before) = stage.show.sim else {
                unreachable!()
            };
            stage.show.step(&mut stage.rng);
            let Sim::Snake(after) = stage.show.sim else {
                unreachable!()
            };
            let cells: Vec<_> = after.cells().collect();
            longest = longest.max(cells.len());
            assert!((3..=16).contains(&cells.len()));
            for pair in cells.windows(2) {
                assert!(near(pair[0], pair[1]), "seed {seed} tick {tick}: torn body");
            }
            // Only a crash followed by its flash may put a new snake somewhere else.
            if !before.crashed() && !after.crashed() {
                let old = before.cells().next().unwrap();
                assert!(near(old, cells[0]), "seed {seed} tick {tick}: head jumped");
                moves += 1;
            }
        }
        assert!(moves > 5000, "seed {seed}: the snake mostly sat still");
        assert!(longest >= 10, "seed {seed}: the snake never grew");
    }
}

#[test]
fn invaders_march_a_cell_at_a_time_and_new_waves_fly_in_from_above() {
    for seed in SEEDS {
        let mut stage = playing(Scene::Thinking, Act::Invaders, seed);
        let (mut kills, mut waves) = (0, 0);
        for tick in 0..6000 {
            let Sim::Invaders(before) = stage.show.sim else {
                unreachable!()
            };
            stage.show.step(&mut stage.rng);
            let Sim::Invaders(after) = stage.show.sim else {
                unreachable!()
            };
            let (x0, y0, alive, ship) = before.formation();
            let (x1, y1, alive1, ship1) = after.formation();
            assert!(
                (ship - ship1).abs() <= 1,
                "seed {seed} tick {tick}: ship jumped"
            );
            if alive1 == 0xff && alive != 0xff {
                // A new wave starts above the screen and flies down into view.
                assert!(y1 < 0, "seed {seed} tick {tick}: a wave appeared in view");
                waves += 1;
            } else {
                assert!(
                    (x0 - x1).abs() + (y0 - y1).abs() <= 1,
                    "seed {seed} tick {tick}"
                );
                kills += (alive & !alive1).count_ones();
            }
            assert!(!(before.landed() && alive1 == 0xff && y1 >= 0));
        }
        assert!(kills > 300, "seed {seed}: the ship hardly hits ({kills})");
        assert!(waves > 30, "seed {seed}: waves are not cleared ({waves})");
    }
}

#[test]
fn breakout_ball_moves_a_cell_at_a_time_and_walls_are_rebuilt() {
    for seed in SEEDS {
        let mut stage = playing(Scene::Thinking, Act::Breakout, seed);
        let mut rebuilt = 0;
        for tick in 0..6000 {
            let Sim::Breakout(before) = stage.show.sim else {
                unreachable!()
            };
            stage.show.step(&mut stage.rng);
            let Sim::Breakout(after) = stage.show.sim else {
                unreachable!()
            };
            let (x0, y0, waiting, bricks) = before.ball();
            let (x1, y1, waiting1, bricks1) = after.ball();
            if !waiting && !waiting1 {
                assert!(
                    (x0 - x1).abs() <= 1 && (y0 - y1).abs() <= 1,
                    "seed {seed} tick {tick}"
                );
            }
            if bricks == 0 && bricks1 != 0 {
                rebuilt += 1;
            }
        }
        assert!(
            rebuilt >= 3,
            "seed {seed}: the wall was cleared {rebuilt} times"
        );
    }
}

#[test]
fn no_act_jumps_back_to_its_start_at_the_old_eight_frame_loop() {
    // The old sprites were eight-frame loops, so frame 8 was frame 0 again. The games now carry
    // on: frame 8 continues frame 7, and frames 8, 16, 24 … are not the opening frame.
    for act in [
        Act::Snake,
        Act::Invaders,
        Act::Breakout,
        Act::Pong,
        Act::Tower,
        Act::Notepad,
        Act::Coder,
        Act::Prompt,
        Act::Progress,
        Act::Race,
        Act::Checklist,
        Act::Rocket,
        Act::Scroll,
        Act::Quill,
        Act::Herd,
    ] {
        let scene = Scene::ALL
            .into_iter()
            .find(|scene| scene.acts().contains(&act))
            .expect("scene");
        for seed in SEEDS {
            let mut stage = playing(scene, act, seed);
            let opening = stage.show;
            let first = frame(&stage);
            let mut frames = vec![first];
            for _ in 0..64 {
                stage.show.step(&mut stage.rng);
                frames.push(frame(&stage));
                assert_ne!(
                    stage.show, opening,
                    "{act:?} seed {seed}: back to the start"
                );
            }
            let loops = (1..8).filter(|k| frames[k * 8] == first).count();
            assert!(loops < 7, "{act:?} seed {seed}: still an eight-frame loop");
        }
    }
}

#[test]
fn a_long_activity_sweeps_through_all_its_acts_without_a_cut() {
    for scene in [
        Scene::Thinking,
        Scene::Reading,
        Scene::Testing,
        Scene::Waiting,
    ] {
        let mut stage = Stage::new(scene, 3);
        let mut seen = vec![stage.act()];
        let mut sweeps = 0;
        for _ in 0..(DWELL_MS / scene.tick_ms()) as usize * 20 {
            let before = frame(&stage);
            stage.step();
            if let Some((old, swept)) = stage.leaving {
                if swept == 0 {
                    sweeps += 1;
                    seen.push(stage.act());
                }
                // Right of the sweep bar the old act is still exactly as it was.
                let edge =
                    ((i32::from(swept) + 1) * GRID.0 / (i32::from(SWEEP_TICKS) + 1)) as usize;
                let (old_frame, _) = paint(|r| old.draw(&mut clip(r, 0, GRID.0)));
                let now = frame(&stage);
                for row in 0..GRID.1 as usize {
                    assert_eq!(now[row][edge + 1..], old_frame[row][edge + 1..]);
                    assert_eq!(now[row][edge], Some(Ink::Accent));
                }
            } else if stage.show.tick > 1 {
                // Between sweeps a frame only moves on from the one before.
                assert!(changed(&before, &frame(&stage)) < 140, "{scene:?}");
            }
        }
        for act in scene.acts() {
            assert!(seen.contains(act), "{scene:?} never played {act:?}");
        }
        assert!(sweeps >= scene.acts().len(), "{scene:?}: {sweeps} sweeps");
    }
}

#[test]
fn going_back_to_a_scene_resumes_its_game_and_a_new_turn_does_not_restart_it() {
    let mut stage = playing(Scene::Thinking, Act::Snake, 9);
    for _ in 0..50 {
        stage.step();
    }
    let snake = stage.show;
    // A new turn that is still thinking carries on untouched.
    stage.set_scene(Scene::Thinking, 1234);
    assert_eq!(stage.show, snake);
    // A file read in between, then back to the same snake, frozen where it was left.
    stage.set_scene(Scene::Reading, 9);
    assert_eq!(stage.scene(), Scene::Reading);
    assert!(stage.leaving.is_some());
    for _ in 0..12 {
        stage.step();
    }
    stage.set_scene(Scene::Terminal, 9);
    stage.step();
    stage.set_scene(Scene::Thinking, 9);
    assert_eq!(stage.show, snake);
    // Reading was parked too, behind thinking.
    stage.set_scene(Scene::Reading, 9);
    assert_eq!(stage.show.tick, 12);
}

#[test]
fn a_finale_always_plays_one_fresh_act_to_its_end() {
    for seed in SEEDS {
        let mut stage = Stage::new(Scene::Thinking, seed);
        for _ in 0..20 {
            stage.step();
        }
        for finale in Scene::ALL.into_iter().filter(|s| s.one_shot().is_some()) {
            stage.set_scene(finale, seed);
            assert_eq!(stage.tick(), 0);
            let act = stage.act();
            assert!(finale.acts().contains(&act));
            for _ in 0..finale.one_shot().unwrap() {
                stage.step();
                assert_eq!(stage.act(), act, "a finale rotated");
            }
            stage.set_scene(Scene::Thinking, seed);
        }
        // A second turn that ends the same way replays the finale from its start.
        stage.set_scene(Scene::Done, seed);
        for _ in 0..10 {
            stage.step();
        }
        stage.set_scene(Scene::Done, seed + 1);
        assert_eq!(stage.tick(), 0);
    }
}

#[test]
fn the_still_frame_for_reduced_motion_depends_only_on_scene_and_seed() {
    for scene in Scene::ALL {
        for seed in SEEDS {
            let a = Stage::still(scene, seed);
            assert_eq!(a, Stage::still(scene, seed));
            assert_eq!(frame(&a), frame(&Stage::still(scene, seed)));
            if scene.painted_by_stage() && scene != Scene::Stopped {
                assert!(frame(&a).iter().flatten().any(Option::is_some), "{scene:?}");
            }
        }
    }
}

#[test]
fn with_motion_reduced_after_a_rotation_a_click_opens_the_game_on_screen() {
    // Seed 1 thinks with Snake first; let it rotate to another game.
    let mut stage = Stage::new(Scene::Thinking, 1);
    let first = stage.cartridge();
    while stage.cartridge() == first {
        stage.step();
    }
    let still = Stage::still(Scene::Thinking, 1);
    assert_ne!(stage.cartridge(), still.cartridge());
    // Reduced motion draws the still frame, and the click opens its game.
    let shown = stage.shown(1, false);
    assert_eq!(shown, still);
    assert_eq!(frame(&shown), frame(&still));
    assert_eq!(shown.cartridge(), still.cartridge());
    // With motion the playing stage is both drawn and opened.
    assert_eq!(stage.shown(1, true), stage);
}

#[test]
fn a_stage_is_small_plain_data() {
    fn plain<T: Copy + Send + Sync + 'static>() {}
    plain::<Stage>();
    let bytes = std::mem::size_of::<Stage>();
    assert!(bytes <= 512, "a stage takes {bytes} bytes");
}

#[test]
fn every_tenth_pet_earns_a_heart() {
    let mut ox = Pet::default();
    let hearts: Vec<usize> = (1..=30)
        .filter(|_| {
            ox.pet();
            ox.heart()
        })
        .collect();
    assert_eq!(hearts, [10, 20, 30]);
}
