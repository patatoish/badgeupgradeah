mod themes;
mod tui;

use badgeupgrader_core::{
    discord::{
        self, DISPATCH_BATCH_LIMIT, NETWORK_COOLDOWN_MS, RuntimeClientContext,
        TelemetryEventFabricator,
    },
    gametime::{self, AutoProgress},
    hypesquad::{self, House},
    reqwest,
    secret_store,
    session::AccountSessionState,
    streamer::{self, StreamerStats},
    updater,
    watcher,
};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use themes::{Palette, RESET, ThemeKind, fg, fg_bold};

const TOKEN_SNIPPET: &str = "copy(((w=webpackChunkdiscord_app).push([[Symbol()],{},o=>{try{Object.values(o.c).some(e=>e.exports?.setToken&&(w.t=e.exports.getToken()))}catch{}}]),w.t))";

#[tokio::main]
async fn main() {
    let client = reqwest::Client::new();
    let mut state = AccountSessionState::restore();

    if std::env::args().any(|a| a == "--run-gametime") {
        if let Err(e) = gametime::run_endpoint_batch(&client, &mut state, |m| println!("{m}")).await {
            eprintln!("GameTime error: {e}");
            std::process::exit(1);
        }
        return;
    }

    let mut theme = ThemeKind::from_name(&state.theme);
    updater::cleanup_old_binary();
    tui::enter_ui();
    if ensure_update_check(&client, theme.palette()).await {
        tui::leave_ui();
        return;
    }
    ensure_first_run_setup(&client, &mut state, theme.palette()).await;

    loop {
        let p = theme.palette();
        let gt = AutoProgress::load();
        let stats = StreamerStats::load();
        let total_hrs = state.total_stream_hours_claimed.max(stats.hours);
        let (tier_lvl, tier_name, _) = streamer::tier_for_hours(total_hrs);
        let tok_status = if state.token.is_empty() { "no token" } else { "token saved" };
        let sub = format!(
            "{} · {:.1}h GameTime · Stream Tier {} ({}) · Theme: {}",
            tok_status,
            gt.hours.max(state.total_hours_claimed),
            tier_lvl,
            tier_name,
            theme.name()
        );

        let choice = tui::arrow_menu(
            p,
            "Main Menu",
            &[
                "Game Time (Endpoint & Scheduler)",
                "Game Variety",
                "Go Live Streamer",
                "Start Watcher (Alt + DAVE)",
                "HypeSquad Picker",
                "Inspect Profile & Badges",
                "Credentials & Storage",
                "Theme Changer",
                "Exit",
            ],
            &sub,
        );

        match choice {
            Some(0) => menu_gametime(&client, &mut state, p).await,
            Some(1) => menu_variety(&client, &mut state, p).await,
            Some(2) => menu_streamer(&client, &mut state, p).await,
            Some(3) => menu_watcher(&mut state, p).await,
            Some(4) => menu_hypesquad(&client, &state, p).await,
            Some(5) => menu_profile(&client, &state, p).await,
            Some(6) => menu_credentials(&client, &mut state, p).await,
            Some(7) => {
                if let Some(new_theme) = menu_theme(p, theme) {
                    theme = new_theme;
                    state.theme = theme.name().to_string();
                    let _ = state.persist();
                }
            }
            Some(8) | None => {
                tui::leave_ui();
                break;
            }
            _ => {}
        }
    }
}

async fn ensure_update_check(client: &reqwest::Client, p: Palette) -> bool {
    let cur = env!("CARGO_PKG_VERSION");
    let Some(latest) = updater::check_latest_version(client, cur).await else {
        return false;
    };

    let sub = format!("New version available: v{cur} -> {latest}");
    match tui::arrow_menu(
        p,
        "Update Available",
        &[
            "Update Now (verify SHA256 & restart)",
            "Skip for Now",
        ],
        &sub,
    ) {
        Some(0) => {
            tui::draw_header(p, &format!("Updating to {latest}"));
            tui::info(p, "update", &format!("downloading {latest} and verifying SHA256SUMS..."));
            match updater::download_and_replace(client, &latest).await {
                Ok(exe) => {
                    tui::ok(p, "update", "verified and installed — restarting...");
                    let _ = std::process::Command::new(&exe).spawn();
                    return true;
                }
                Err(e) => {
                    tui::err(p, "update", &e.to_string());
                    tui::set_available_update(latest);
                    tui::pause(p, "continue anyway");
                }
            }
        }
        _ => {
            tui::set_available_update(latest);
        }
    }
    false
}

async fn ensure_first_run_setup(client: &reqwest::Client, state: &mut AccountSessionState, p: Palette) {
    if state.token.is_empty() {
        tui::draw_header(p, "First-Time Setup");
        let copied = tui::copy_to_clipboard(TOKEN_SNIPPET);
        let mut guide = vec![
            "1. Open https://discord.com/app in your browser and log in.".to_string(),
            "2. Press Ctrl+Shift+I (F12) -> Console tab.".to_string(),
            if copied {
                "3. Snippet copied to clipboard! Type 'allow pasting' if asked, then Ctrl+V + Enter.".to_string()
            } else {
                "3. Paste the console snippet from Credentials -> Enter to copy your token.".to_string()
            },
            "4. Paste your token below (input is masked with *).".to_string(),
        ];
        if !copied {
            guide.push(format!("   Snippet: {TOKEN_SNIPPET}"));
        }
        tui::panel(p, "Discord Account Setup", &guide);
        println!();

        for attempt in 1..=3 {
            let raw = tui::masked_input(p, "Discord Token (Enter to skip)");
            if raw.is_empty() {
                tui::info(p, "setup", "skipped — you can add your token anytime in Credentials & Storage");
                tui::pause(p, "continue to menu");
                break;
            }
            let cleaned = discord::clean_token(&raw);
            let ctx = RuntimeClientContext::initialize(client).await;
            match discord::request_analytics_credential(client, &cleaned, &ctx.encoded_properties).await {
                Ok((cred, user)) => {
                    state.token = cleaned;
                    state.analytics_token = cred;
                    state.fetched_at = discord::now_sec();
                    let _ = state.persist();
                    tui::ok(p, "account", &format!("logged in as @{} ({})", user.username, user.id));
                    break;
                }
                Err(e) => {
                    tui::err(p, &format!("attempt {attempt}/3"), &e.to_string());
                    if attempt == 3 {
                        tui::pause(p, "continue to menu");
                    }
                }
            }
        }
    }

    if !state.token.is_empty() && state.cookie.is_empty() {
        tui::info(p, "cookie", "fetching base cookie from discord.com...");
        let c = discord::fetch_base_cookies(client).await;
        if !c.is_empty() {
            state.cookie = c;
            let _ = state.persist();
            tui::ok(p, "cookie", "saved automatically");
        } else {
            tui::info(p, "cookie", "could not auto-fetch; if requests get 403, paste cookie in Credentials");
        }
        tui::pause(p, "open main menu");
    }
}

async fn menu_gametime(client: &reqwest::Client, state: &mut AccountSessionState, p: Palette) {
    loop {
        let gt = AutoProgress::load();
        let sub = format!(
            "{} titles · {:.1}h total · {:.1}h/{:.0}h today",
            gt.games,
            gt.hours,
            gt.hours_today(),
            gametime::AUTO_DAILY_HOURS
        );
        match tui::arrow_menu(
            p,
            "Game Time",
            &[
                "Run Today's Batch Now",
                "Install Daily Task (Task Scheduler / cron)",
                "Remove Daily Task",
                "Show Progress Details",
                "Back",
            ],
            &sub,
        ) {
            Some(0) => {
                let mut lb = tui::LogBox::new(p, "Game Time", "Submitting daily batch", 10);
                match gametime::run_endpoint_batch(client, state, |m| lb.push_info("gametime", &m)).await {
                    Ok((done, failed)) => {
                        if failed {
                            lb.push_err("gametime", &format!("stopped with {done} submitted"));
                        } else {
                            lb.push_ok("gametime", &format!("{done} title(s) submitted"));
                        }
                    }
                    Err(e) => lb.push_err("gametime", &e.to_string()),
                }
                tui::pause(p, "go back");
            }
            Some(1) => {
                tui::draw_header(p, "Game Time — Scheduler");
                let raw = tui::prompt_line(p, &format!("Time of day HH:MM [{}]", gametime::SCHEDULE_DEFAULT_TIME));
                let when = if raw.is_empty() { gametime::SCHEDULE_DEFAULT_TIME } else { &raw };
                match gametime::install_schedule(when) {
                    Ok(()) => tui::ok(p, "schedule", &format!("daily task installed at {when}")),
                    Err(e) => tui::err(p, "schedule", &e.to_string()),
                }
                tui::pause(p, "go back");
            }
            Some(2) => {
                tui::draw_header(p, "Game Time — Scheduler");
                match gametime::remove_schedule() {
                    Ok(()) => tui::ok(p, "schedule", "daily task removed"),
                    Err(e) => tui::err(p, "schedule", &e.to_string()),
                }
                tui::pause(p, "go back");
            }
            Some(3) => {
                tui::draw_header(p, "Game Time — Status");
                tui::panel(
                    p,
                    "Progress",
                    &[
                        format!("Titles submitted: {}", gt.games),
                        format!("Total hours:      {:.2}h", gt.hours),
                        format!("Today:            {:.2}h / {:.0}h", gt.hours_today(), gametime::AUTO_DAILY_HOURS),
                        format!("Titles left today:{}", gt.titles_left_today()),
                        format!("Last result:      {}", if gt.last_result.is_empty() { "none" } else { &gt.last_result }),
                    ],
                );
                tui::pause(p, "go back");
            }
            _ => return,
        }
    }
}

async fn menu_variety(client: &reqwest::Client, state: &mut AccountSessionState, p: Palette) {
    tui::draw_header(p, "Game Variety");
    let hrs_in = tui::prompt_line(p, &format!("Hours per title [{}]", discord::VARIETY_DEFAULT_HOURS));
    let hours: f64 = hrs_in.parse().unwrap_or(discord::VARIETY_DEFAULT_HOURS).clamp(0.1, 24.0);
    let cnt_in = tui::prompt_line(p, "Number of titles [50]");
    let limit: usize = cnt_in.parse().unwrap_or(50).max(1);

    let mut lb = tui::LogBox::new(p, "Game Variety", &format!("{limit} titles · {hours:.2}h each"), 10);
    let ctx = RuntimeClientContext::initialize(client).await;
    if let Err(e) = discord::synchronize_credentials(client, state, &ctx.encoded_properties).await {
        lb.push_err("auth", &e.to_string());
        tui::pause(p, "go back");
        return;
    }

    lb.push_info("catalog", "loading detectable games...");
    let Ok(titles) = discord::load_game_catalog(client).await else {
        lb.push_err("catalog", "failed to load detectable games");
        tui::pause(p, "go back");
        return;
    };

    let used: std::collections::HashSet<String> = state.used_games.iter().cloned().collect();
    let unused: Vec<_> = titles.into_iter().filter(|t| !used.contains(&t.title_id)).collect();
    if unused.is_empty() {
        lb.push_ok("variety", "all detectable titles have already been claimed");
        tui::pause(p, "go back");
        return;
    }

    let slice = &unused[..unused.len().min(limit)];
    let fabricator = TelemetryEventFabricator::default();
    let duration_ms = (hours * 3_600_000.0).round() as u64;
    let mut ok_count = 0usize;

    for (idx, chunk) in slice.chunks(DISPATCH_BATCH_LIMIT).enumerate() {
        let mut events = Vec::new();
        for t in chunk {
            events.extend(fabricator.assemble_complete_session(t, duration_ms, state, &ctx));
        }
        let code = fabricator.post_telemetry_batch(client, &events, state, &ctx).await;
        if code == 204 {
            for t in chunk {
                state.used_games.push(t.title_id.clone());
            }
            state.total_games_claimed += chunk.len() as u64;
            state.total_hours_claimed += chunk.len() as f64 * hours;
            let _ = state.persist();
            ok_count += chunk.len();
            lb.push_ok(&format!("batch {}", idx + 1), &format!("{ok_count}/{} accepted", slice.len()));
        } else {
            lb.push_err(&format!("batch {}", idx + 1), &format!("HTTP {code}, stopping"));
            break;
        }
        tokio::time::sleep(Duration::from_millis(NETWORK_COOLDOWN_MS)).await;
    }
    lb.push_ok("done", &format!("finished: {ok_count} titles accepted"));
    tui::pause(p, "go back");
}

async fn menu_streamer(client: &reqwest::Client, state: &mut AccountSessionState, p: Palette) {
    tui::draw_header(p, "Go Live Streamer");
    let stats = StreamerStats::load();
    let total_hrs = state.total_stream_hours_claimed.max(stats.hours);
    let (lvl, name, next) = streamer::tier_for_hours(total_hrs);
    let next_str = next
        .map(|(nl, nn, req)| format!("{total_hrs:.1} / {req}h -> Tier {nl} ({nn})"))
        .unwrap_or_else(|| "Max tier reached".into());
    tui::panel(
        p,
        "Streaming Tier",
        &[
            format!("Current: Tier {lvl} ({name})"),
            format!("Progress: {next_str}"),
            format!("Watcher alt: {}", if state.watcher_token.is_empty() { "not set" } else { "saved" }),
        ],
    );
    println!();
    let g_hint = if state.last_guild_id.is_empty() { "auto" } else { &state.last_guild_id };
    let guild = tui::prompt_line(p, &format!("Guild ID [{g_hint}]"));
    let guild = if guild.is_empty() { state.last_guild_id.clone() } else { guild };
    let c_hint = if state.last_channel_id.is_empty() { "auto" } else { &state.last_channel_id };
    let ch_raw = tui::prompt_line(p, &format!("Voice Channel ID or Link [{c_hint}]"));
    let ch_in = if ch_raw.is_empty() { state.last_channel_id.clone() } else { ch_raw };
    let parsed = streamer::parse_voice_channel_ref(&ch_in);
    let channel = if parsed.is_empty() { ch_in } else { parsed };
    let mins: u64 = tui::prompt_line(p, "Duration in minutes (0 = until Esc/q) [60]").parse().unwrap_or(60);

    let w_default = if state.watcher_token.is_empty() { "n" } else { "y" };
    let w_prompt = if state.watcher_token.is_empty() {
        "Run Watcher alt in this session too? [y/N]"
    } else {
        "Run saved Watcher alt in this session too? [Y/n]"
    };
    let w_ans = tui::prompt_line(p, w_prompt);
    let use_watcher = if w_ans.is_empty() {
        w_default == "y"
    } else {
        w_ans.trim().to_ascii_lowercase().starts_with('y')
    };
    if use_watcher && state.watcher_token.is_empty() {
        let raw = tui::masked_input(p, "Watcher Alt Token (Enter to skip)");
        state.watcher_token = discord::clean_token(&raw);
    }

    state.last_guild_id = guild.clone();
    state.last_channel_id = channel.clone();
    let _ = state.persist();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_sig = stop.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        stop_sig.store(true, Ordering::Relaxed);
    });
    let key_handle = tui::spawn_stop_listener(stop.clone());

    let lb = Arc::new(Mutex::new(tui::LogBox::new(p, "Go Live Streamer", "Press Esc or q to stop and return", 10)));

    let mut watcher_task = None;
    if use_watcher && !state.watcher_token.is_empty() {
        let ctx = RuntimeClientContext::initialize(client).await;
        if let Ok((user, _)) = discord::fetch_user_profile_and_badges(client, &state.token, &ctx.encoded_properties).await {
            let w_tok = state.watcher_token.clone();
            let w_stop = stop.clone();
            let w_lb = lb.clone();
            let w_lb_err = lb.clone();
            let w_guild = if guild.is_empty() { None } else { Some(guild.clone()) };
            let w_chan = if channel.is_empty() { None } else { Some(channel.clone()) };
            let w_lg = Arc::new(move |m: String| w_lb.lock().unwrap().push_info("watcher", &m));
            watcher_task = Some(tokio::spawn(async move {
                if let Err(e) = watcher::run_watcher(w_tok, user.id, w_guild, w_chan, w_stop, w_lg).await {
                    w_lb_err.lock().unwrap().push_err("watcher", &e.to_string());
                }
            }));
        }
    }

    let lb_cb = lb.clone();
    let lg = Arc::new(move |m: String| lb_cb.lock().unwrap().push_info("stream", &m));
    if let Err(e) = streamer::run_stream_session(state, guild, channel, mins, stop.clone(), lg).await {
        lb.lock().unwrap().push_err("stream", &e.to_string());
    }
    stop.store(true, Ordering::Relaxed);
    if let Some(wt) = watcher_task {
        let _ = wt.await;
    }
    let _ = key_handle.join();
    tui::pause(p, "go back");
}

async fn menu_watcher(state: &mut AccountSessionState, p: Palette) {
    tui::draw_header(p, "Watcher (Alt Account + DAVE E2EE)");
    if state.watcher_token.is_empty() {
        let raw = tui::masked_input(p, "Alt Account Token");
        state.watcher_token = discord::clean_token(&raw);
        let _ = state.persist();
    } else {
        tui::info(p, "token", "using saved alt account token");
    }
    let target = tui::prompt_line(p, "Target User ID (main account)");
    let guild = tui::prompt_line(p, "Guild ID (optional, Enter for auto)");
    let channel = tui::prompt_line(p, "Channel ID (optional, Enter for auto)");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_sig = stop.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        stop_sig.store(true, Ordering::Relaxed);
    });
    let key_handle = tui::spawn_stop_listener(stop.clone());

    let lb = Arc::new(Mutex::new(tui::LogBox::new(p, "Watcher (Alt + DAVE)", "Press Esc or q to stop and return", 10)));
    let lb_cb = lb.clone();
    let lg = Arc::new(move |m: String| lb_cb.lock().unwrap().push_info("watcher", &m));
    if let Err(e) = watcher::run_watcher(
        state.watcher_token.clone(),
        target,
        if guild.is_empty() { None } else { Some(guild) },
        if channel.is_empty() { None } else { Some(channel) },
        stop.clone(),
        lg,
    )
    .await
    {
        lb.lock().unwrap().push_err("watcher", &e.to_string());
    }
    stop.store(true, Ordering::Relaxed);
    let _ = key_handle.join();
    tui::pause(p, "go back");
}

async fn menu_hypesquad(client: &reqwest::Client, state: &AccountSessionState, p: Palette) {
    let pick = tui::arrow_menu(
        p,
        "HypeSquad Picker",
        &[
            "Join Bravery",
            "Join Brilliance",
            "Join Balance",
            "Leave HypeSquad",
            "Back",
        ],
        "Choose your HypeSquad house",
    );
    let house = match pick {
        Some(0) => Some(House::Bravery),
        Some(1) => Some(House::Brilliance),
        Some(2) => Some(House::Balance),
        Some(3) => None,
        _ => return,
    };
    tui::draw_header(p, "HypeSquad Picker");
    match hypesquad::set_house(client, &state.token, house).await {
        Ok((st, _txt)) if st == 200 || st == 204 => {
            tui::ok(p, "hypesquad", &format!("updated (HTTP {st})"));
        }
        Ok((st, txt)) => tui::err(p, "hypesquad", &format!("HTTP {st}: {txt}")),
        Err(e) => tui::err(p, "hypesquad", &e.to_string()),
    }
    tui::pause(p, "go back");
}

async fn menu_profile(client: &reqwest::Client, state: &AccountSessionState, p: Palette) {
    tui::draw_header(p, "Inspect Profile & Badges");
    let ctx = RuntimeClientContext::initialize(client).await;
    match discord::fetch_user_profile_and_badges(client, &state.token, &ctx.encoded_properties).await {
        Ok((user, badges)) => {
            let mut lines = vec![format!("{}Account:{} {} (@{}, ID: {})", fg_bold(p.primary), RESET, user.global_name, user.username, user.id)];
            if badges.is_empty() {
                lines.push(format!("{}No badges returned.{}", fg(p.muted), RESET));
            } else {
                for b in badges {
                    lines.push(format!("{}•{} {} {}({}){}", fg_bold(p.ok), RESET, b.description, fg(p.muted), b.id, RESET));
                }
            }
            tui::panel(p, "Profile & Badges", &lines);
        }
        Err(e) => tui::err(p, "profile", &e.to_string()),
    }
    tui::pause(p, "go back");
}

async fn menu_credentials(client: &reqwest::Client, state: &mut AccountSessionState, p: Palette) {
    loop {
        let store = if secret_store::available() { "DPAPI / Keyring" } else { "Plaintext 0600" };
        match tui::arrow_menu(
            p,
            "Credentials & Storage",
            &[
                "Set Discord Account Token (masked)",
                "Fetch Fresh Base Cookie",
                "Paste Cookie Header",
                "Set Executable Fingerprint",
                "Set Watcher Alt Token (masked)",
                "Verify Saved Token",
                "Back",
            ],
            &format!("Storage: {store}"),
        ) {
            Some(0) => {
                tui::draw_header(p, "Set Account Token");
                let raw = tui::masked_input(p, "Discord Token");
                if !raw.is_empty() {
                    state.token = discord::clean_token(&raw);
                    state.fetched_at = 0;
                    let _ = state.persist();
                    tui::ok(p, "token", "saved to encrypted session.json");
                }
                tui::pause(p, "go back");
            }
            Some(1) => {
                tui::draw_header(p, "Fetch Base Cookie");
                let c = discord::fetch_base_cookies(client).await;
                if c.is_empty() {
                    tui::err(p, "cookie", "failed to fetch base cookie");
                } else {
                    state.cookie = c;
                    let _ = state.persist();
                    tui::ok(p, "cookie", "fetched and saved");
                }
                tui::pause(p, "go back");
            }
            Some(2) => {
                tui::draw_header(p, "Paste Cookie");
                let raw = tui::prompt_line(p, "Cookie header");
                if !raw.is_empty() {
                    state.cookie = discord::extract_cookie_header(&raw);
                    let _ = state.persist();
                    tui::ok(p, "cookie", "saved");
                }
                tui::pause(p, "go back");
            }
            Some(3) => {
                tui::draw_header(p, "Executable Fingerprint");
                let fp = tui::prompt_line(p, "Fingerprint");
                state.fingerprint = fp;
                let _ = state.persist();
                tui::ok(p, "fingerprint", "saved");
                tui::pause(p, "go back");
            }
            Some(4) => {
                tui::draw_header(p, "Watcher Alt Token");
                let raw = tui::masked_input(p, "Alt Token");
                if !raw.is_empty() {
                    state.watcher_token = discord::clean_token(&raw);
                    let _ = state.persist();
                    tui::ok(p, "watcher", "saved");
                }
                tui::pause(p, "go back");
            }
            Some(5) => {
                tui::draw_header(p, "Verify Token");
                let ctx = RuntimeClientContext::initialize(client).await;
                match discord::request_analytics_credential(client, &state.token, &ctx.encoded_properties).await {
                    Ok((_, u)) => tui::ok(p, "verify", &format!("valid token for @{} ({})", u.username, u.id)),
                    Err(e) => tui::err(p, "verify", &e.to_string()),
                }
                tui::pause(p, "go back");
            }
            _ => return,
        }
    }
}

fn menu_theme(p: Palette, current: ThemeKind) -> Option<ThemeKind> {
    let names: Vec<&str> = ThemeKind::ALL.iter().map(|t| t.name()).collect();
    let pick = tui::arrow_menu(
        p,
        "Theme Changer",
        &names,
        &format!("Current: {}", current.name()),
    )?;
    ThemeKind::ALL.get(pick).copied()
}
