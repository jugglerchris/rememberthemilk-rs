#![deny(warnings)]
use anyhow::bail;
use clap::Parser;
#[cfg(feature = "cache")]
use etcetera::{AppStrategy, AppStrategyArgs};
use log::{info, trace};
#[cfg(feature = "cache")]
use rememberthemilk::cache::TaskCache;
use rememberthemilk::{Perms, API};
use serde::{Deserialize, Serialize};
#[cfg(feature = "cache")]
use sqlx::AssertSqlSafe;
use std::collections::HashMap;
#[cfg(feature = "cache")]
use std::path::PathBuf;
use std::process::ExitCode;

const RTM_APP_NAME: &str = "rtm";
const RTM_AUTH_ID: &str = "rtm_auth";
const RTM_SETTINGS: &str = "config";

#[derive(Serialize, Deserialize)]
/// rtm tool user configuration.
/// This is intended to be user-editable.
pub struct Settings {
    /// The default search filter for `rtm tasks` when not otherwise
    /// specified.
    pub filter: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            filter: "status:incomplete AND (dueBefore:today OR due:today)".into(),
        }
    }
}

#[derive(Parser, Debug)]
enum Command {
    /// Operate on tasks
    Tasks {
        #[clap(long)]
        /// Provide a filter string in RTM format.
        filter: Option<String>,

        #[clap(long)]
        /// Look only for items with the given external id.
        extid: Option<String>,
    },
    /// Show all lists
    Lists,
    /// Add a tag to filtered messages
    AddTag {
        tag: String,
        #[clap(long)]
        filter: String,
    },
    /// Add a new task
    AddTask {
        name: String,
        #[clap(long)]
        external_id: Option<String>,
    },
    /// Authorise the app
    AuthApp {
        key: String,
        secret: String,
        #[clap(default_value = "read", long)]
        perm: Perms,
    },
    /// List all methods using reflection
    Methods,
    #[cfg(feature = "cache")]
    /// Synchronize the local db
    Sync,
    #[cfg(feature = "tui")]
    /// Run the TUI
    Tui,
    #[cfg(feature = "cache")]
    /// Run an SQL statement on the database
    Sql { statement: String },
    /// Remove the saved user token
    Logout,
}

#[derive(Copy, Clone, Debug)]
enum ColourOption {
    Auto,
    Always,
    Never,
}

impl std::str::FromStr for ColourOption {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<ColourOption, &'static str> {
        match s {
            "auto" => Ok(ColourOption::Auto),
            "always" => Ok(ColourOption::Always),
            "never" => Ok(ColourOption::Never),
            _ => Err("Invalid option for --colour"),
        }
    }
}

#[derive(Parser, Debug)]
struct Opt {
    #[clap(short, long)]
    verbose: bool,

    #[clap(short, long)]
    smart: bool,

    #[clap(default_value = "auto", long)]
    colour: ColourOption,

    #[clap(subcommand)]
    cmd: Command,
}

impl Opt {
    fn get_stdout(&self) -> termcolor::StandardStream {
        use termcolor::ColorChoice;
        let choice = match self.colour {
            ColourOption::Auto => ColorChoice::Auto,
            ColourOption::Always => ColorChoice::Always,
            ColourOption::Never => ColorChoice::Never,
        };
        termcolor::StandardStream::stdout(choice)
    }
}

async fn get_rtm_api(perm: Perms) -> Result<API, anyhow::Error> {
    trace!("Loading API configuration...");
    let config: rememberthemilk::RTMConfig = confy::load(RTM_APP_NAME, Some(RTM_AUTH_ID))?;
    let mut api = if config.api_key.is_some() && config.api_secret.is_some() {
        info!("Creating API object.");
        API::from_config(config)
    } else {
        eprintln!("Error, no API key saved.  Use `rtm auth-app` to supply them.");
        bail!("No auth key");
    };

    trace!("Checking API permissions...");
    if !api.has_token(perm).await.unwrap() {
        info!("Token doesn't have {perm:?} permission, authenticating...");
        println!("We don't have the correct permissions - trying to authenticate.");
        auth_user(&mut api, perm).await?;
    };
    Ok(api)
}

#[cfg(feature = "cache")]
fn get_db_path() -> Result<PathBuf, anyhow::Error> {
    let strategy = etcetera::choose_app_strategy(AppStrategyArgs {
        top_level_domain: "org".into(),
        author: "Chris Emerson".into(),
        app_name: "rtm".into(),
    })?;

    let cache_dir = strategy.cache_dir();
    std::fs::create_dir_all(&cache_dir)?;

    Ok(strategy.in_cache_dir("sync.sqlite"))
}

#[cfg(feature = "cache")]
async fn get_rtm_cache(api: API) -> Result<TaskCache, anyhow::Error> {
    let db_path = get_db_path()?;

    Ok(TaskCache::new(&db_path, api).await?)
}

async fn auth_user(api: &mut API, perm: Perms) -> Result<(), anyhow::Error> {
    let auth = api.start_auth(perm).await?;
    println!("auth_url: {}", auth.url);
    println!("Press enter when authorised...");
    {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        lines.next().unwrap().unwrap();
    }

    if !api.check_auth(&auth).await? {
        bail!("Error authenticating");
    }
    confy::store(RTM_APP_NAME, Some(RTM_AUTH_ID), api.to_config())?;
    Ok(())
}

async fn auth_app(key: String, secret: String, perm: Perms) -> Result<ExitCode, anyhow::Error> {
    let mut api = API::new(key, secret);

    auth_user(&mut api, perm).await?;
    println!("Successfully authenticated.");
    Ok(ExitCode::SUCCESS)
}

async fn logout() -> Result<ExitCode, anyhow::Error> {
    let mut config: rememberthemilk::RTMConfig = confy::load(RTM_APP_NAME, Some(RTM_AUTH_ID))?;
    config.clear_user_data();
    confy::store(RTM_APP_NAME, Some(RTM_AUTH_ID), config)?;
    Ok(ExitCode::SUCCESS)
}

async fn get_methods(_opts: &Opt) -> Result<ExitCode, anyhow::Error> {
    let api = get_rtm_api(Perms::Read).await?;
    let methods = api.get_methods().await?;
    for method in methods {
        println!("{method}");
    }
    Ok(ExitCode::SUCCESS)
}

fn format_human_time(secs: u64) -> String {
    if secs > 24 * 60 * 60 {
        let days = secs / (24 * 60 * 60);
        format!("{} day{}", days, if days > 1 { "s" } else { "" })
    } else if secs > 60 * 60 {
        let hours = secs / (60 * 60);
        format!("{} hour{}", hours, if hours > 1 { "s" } else { "" })
    } else if secs > 60 {
        let minutes = secs / 60;
        format!("{} minute{}", minutes, if minutes > 1 { "s" } else { "" })
    } else {
        format!("{} sec{}", secs, if secs > 1 { "s" } else { "" })
    }
}

fn format_due_segment(
    time_left: rememberthemilk::TimeLeft,
) -> Option<(String, termcolor::ColorSpec)> {
    use rememberthemilk::TimeLeft::*;
    use termcolor::{Color, ColorSpec};

    match time_left {
        Remaining(secs) => {
            let mut colour = ColorSpec::new();
            if secs < 60 * 60 {
                colour.set_fg(Some(Color::Red));
            } else {
                colour.set_fg(Some(Color::Yellow));
            }
            Some((format_human_time(secs), colour))
        }
        Overdue(secs) => {
            let mut colour = ColorSpec::new();
            colour.set_bg(Some(Color::Red));
            Some((format!("{} ago", format_human_time(secs)), colour))
        }
        Completed | NoDue => None,
    }
}

fn segments_display_width(segments: &[(String, termcolor::ColorSpec)]) -> usize {
    if segments.is_empty() {
        0
    } else {
        segments.iter().map(|(text, _)| text.len()).sum::<usize>() + 2 * (segments.len() - 1)
    }
}

fn write_task_lists<W: termcolor::WriteColor>(
    stdout: &mut W,
    all_tasks: &rememberthemilk::RTMTasks,
    lists: &HashMap<String, rememberthemilk::RTMList>,
    verbose: bool,
) -> Result<(), anyhow::Error> {
    use termcolor::{Color, ColorSpec};

    let mut due_col_width = 0usize;
    let prepared_lists: Vec<_> = all_tasks
        .list
        .iter()
        .map(|list| {
            let rows: Vec<_> = list
                .taskseries
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|ts| {
                    let segments: Vec<(String, ColorSpec)> = ts
                        .task
                        .iter()
                        .filter_map(|task| format_due_segment(task.get_time_left()))
                        .collect();
                    let width = segments_display_width(&segments);
                    due_col_width = due_col_width.max(width);
                    (ts, segments, width)
                })
                .collect();
            (list, rows)
        })
        .collect();

    for (list, rows) in prepared_lists {
        stdout.set_color(ColorSpec::new().set_fg(Some(Color::Magenta)))?;
        let list_name = lists
            .get(&list.id)
            .map(|l| l.name.as_str())
            .unwrap_or(&list.id);
        writeln!(stdout, "#{list_name}")?;
        stdout.reset()?;

        for (ts, segments, width) in rows {
            log::trace!("{:?}", ts.task);
            if due_col_width > 0 {
                for (idx, (text, colour)) in segments.iter().enumerate() {
                    if idx > 0 {
                        stdout.reset()?;
                        write!(stdout, ", ")?;
                    }
                    stdout.set_color(colour)?;
                    write!(stdout, "{text}")?;
                }
                stdout.reset()?;
                let padding = (due_col_width - width) + 2;
                write!(stdout, "{:padding$}", "", padding = padding)?;
                writeln!(stdout, "{}", ts.name)?;
            } else {
                writeln!(stdout, "  {}", ts.name)?;
            }

            if verbose {
                writeln!(stdout, "   id: {}", ts.id)?;
                writeln!(stdout, "   created: {}", ts.created)?;
                writeln!(stdout, "   modified: {}", ts.modified)?;
                writeln!(stdout, "   tags: {:?}", &ts.tags[..])?;
                if let Some(ref repeat) = ts.repeat {
                    if repeat.every {
                        writeln!(stdout, "   repeat: every {}", repeat.rule)?;
                    } else {
                        writeln!(stdout, "   repeat: after {}", repeat.rule)?;
                    }
                }
            }

            if verbose && !ts.task.is_empty() {
                let task = &ts.task[0];
                writeln!(stdout, "    id: {}", task.id)?;
                if let Some(due) = task.due {
                    if task.has_due_time {
                        writeln!(stdout, "    due: {}", due)?;
                    } else {
                        // Remove the time parts, which aren't used.
                        writeln!(stdout, "    due: {}", due.date_naive())?;
                    }
                }
                if let Some(added) = task.added {
                    writeln!(stdout, "    added: {}", added)?;
                }
                if let Some(completed) = task.completed {
                    writeln!(stdout, "    completed: {}", completed)?;
                }
                if let Some(deleted) = task.deleted {
                    writeln!(stdout, "    deleted: {}", deleted)?;
                }
            }
        }
    }
    stdout.reset()?;
    Ok(())
}

fn get_default_filter() -> Result<String, anyhow::Error> {
    let settings: Settings = confy::load(RTM_APP_NAME, RTM_SETTINGS)?;
    Ok(settings.filter)
}

async fn list_tasks(
    opts: &Opt,
    filter: &Option<String>,
    extid: &Option<String>,
) -> Result<ExitCode, anyhow::Error> {
    let api = get_rtm_api(Perms::Read).await?;
    let default_filter = get_default_filter()?;
    let extid_filter;
    let filter = match (filter, extid) {
        (Some(ref s), None) => &s[..],
        (None, Some(ref s)) => {
            extid_filter = api.get_filter_extid(s);
            &extid_filter[..]
        }
        (Some(_), Some(_)) => {
            bail!("Supplying both --filter and --extid is not supported.")
        }
        (None, None) => &default_filter,
    };
    let all_tasks = api.get_tasks_filtered(filter).await?;
    let mut lists = HashMap::new();
    if !all_tasks.list.is_empty() {
        let all_lists = api.get_lists().await?;
        for list in all_lists {
            lists.insert(list.id.clone(), list);
        }
    }
    if all_tasks.list.is_empty() {
        return Ok(ExitCode::from(1));
    }
    let mut stdout = opts.get_stdout();
    write_task_lists(&mut stdout, &all_tasks, &lists, opts.verbose)?;
    Ok(ExitCode::SUCCESS)
}

async fn list_lists() -> Result<ExitCode, anyhow::Error> {
    let api = get_rtm_api(Perms::Read).await?;
    let all_lists = api.get_lists().await?;
    for list in all_lists {
        println!("{}", list.name);
    }
    Ok(ExitCode::SUCCESS)
}

async fn add_tag(filter: String, tag: String) -> Result<ExitCode, anyhow::Error> {
    let api = get_rtm_api(Perms::Write).await?;
    let timeline = api.get_timeline().await?;
    let tasks = api.get_tasks_filtered(&filter).await?;

    for list in tasks.list {
        if let Some(ref v) = list.taskseries {
            for ts in v {
                let to_tag = !ts.tags.contains(&tag);
                if to_tag {
                    println!("  Adding tag to {}...", ts.name);
                    api.add_tag(&timeline, &list, ts, &ts.task[0], &[&tag[..]])
                        .await?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn add_task(
    opt: &Opt,
    name: &str,
    external_id: Option<&str>,
) -> Result<ExitCode, anyhow::Error> {
    let api = get_rtm_api(Perms::Write).await?;
    let timeline = api.get_timeline().await?;

    let added = api
        .add_task(&timeline, name, None, None, external_id, opt.smart)
        .await?;
    if let Some(list) = added {
        if let Some(taskseries) = list.taskseries {
            if !taskseries.is_empty() {
                print_taskseries(&taskseries[0]);
            } else {
                println!("Successful result, but no task in series.")
            }
        } else {
            println!("Successful result, but no task series.")
        }
    } else {
        println!("Successful result, but no list returned.")
    }
    Ok(ExitCode::SUCCESS)
}

fn print_taskseries(task: &rememberthemilk::TaskSeries) {
    println!("Added task id {}", task.id);
    println!("Name: {}", task.name);
    println!("Tags: {}", task.tags.join(", "));
    for task in &task.task {
        if task.completed.is_none() {
            println!("  Due: {:?}", task.due);
        }
    }
}

#[cfg(feature = "cache")]
async fn run_sync(_opt: &Opt) -> Result<ExitCode, anyhow::Error> {
    let cache = get_rtm_cache(get_rtm_api(Perms::Read).await?).await?;

    cache.sync().await?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "cache")]
async fn run_sql(_opt: &Opt, statement: &str) -> Result<ExitCode, anyhow::Error> {
    use rememberthemilk::cache;

    cache::run_raw_sql(&get_db_path()?, AssertSqlSafe(statement)).await?;

    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "tui")]
mod tui;

#[tokio::main]
async fn main() -> Result<ExitCode, anyhow::Error> {
    env_logger::init();

    #[cfg(feature = "console-subscriber")]
    console_subscriber::init();

    let opt = Opt::parse();
    Ok(match opt.cmd {
        Command::Tasks {
            ref filter,
            ref extid,
        } => list_tasks(&opt, filter, extid).await?,
        Command::Lists => list_lists().await?,
        Command::AddTag { filter, tag } => add_tag(filter, tag).await?,
        Command::AddTask {
            ref name,
            ref external_id,
        } => add_task(&opt, name, external_id.as_deref()).await?,
        Command::AuthApp { key, secret, perm } => auth_app(key, secret, perm).await?,
        Command::Methods => get_methods(&opt).await?,
        #[cfg(feature = "cache")]
        Command::Sync => run_sync(&opt).await?,
        #[cfg(feature = "tui")]
        Command::Tui => tui::tui().await?,
        #[cfg(feature = "cache")]
        Command::Sql { ref statement } => run_sql(&opt, statement).await?,
        Command::Logout => logout().await?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Duration, Utc};
    use rememberthemilk::{RTMList, RTMLists, RTMTasks, Task, TaskSeries, TimeLeft};
    use termcolor::{Buffer, Color};

    fn make_task(
        id: &str,
        due: Option<DateTime<Utc>>,
        has_due_time: bool,
        completed: Option<DateTime<Utc>>,
    ) -> Task {
        Task {
            id: id.into(),
            due,
            has_due_time,
            deleted: None,
            added: None,
            completed,
            priority: "N".into(),
        }
    }

    fn make_taskseries(id: &str, name: &str, tasks: Vec<Task>) -> TaskSeries {
        let ts = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        TaskSeries {
            id: id.into(),
            name: name.into(),
            created: ts,
            modified: ts,
            source: "api".into(),
            url: String::new(),
            parent_task_id: None,
            notes: vec![],
            task: tasks,
            tags: vec!["cli".into()],
            repeat: None,
        }
    }

    fn make_tasks(list: Vec<RTMLists>) -> RTMTasks {
        let mut tasks = RTMTasks::default();
        tasks.list = list;
        tasks
    }

    #[test]
    fn test_format_due_segment() {
        let (text, colour) = format_due_segment(TimeLeft::Remaining(30 * 60)).unwrap();
        assert_eq!(text, "30 minutes");
        assert_eq!(colour.fg(), Some(&Color::Red));
        assert_eq!(colour.bg(), None);

        let (text, colour) = format_due_segment(TimeLeft::Remaining(2 * 60 * 60 + 60)).unwrap();
        assert_eq!(text, "2 hours");
        assert_eq!(colour.fg(), Some(&Color::Yellow));
        assert_eq!(colour.bg(), None);

        let (text, colour) = format_due_segment(TimeLeft::Overdue(15 * 60 + 30)).unwrap();
        assert_eq!(text, "15 minutes ago");
        assert_eq!(colour.bg(), Some(&Color::Red));
        assert_eq!(colour.fg(), None);

        assert!(format_due_segment(TimeLeft::Completed).is_none());
        assert!(format_due_segment(TimeLeft::NoDue).is_none());
    }

    #[test]
    fn test_write_task_lists_aligns_columns_across_lists() {
        let now = Utc::now();
        let all_tasks = make_tasks(vec![
            RTMLists {
                id: "1".into(),
                taskseries: Some(vec![
                    make_taskseries(
                        "10",
                        "Pay rent",
                        vec![make_task(
                            "100",
                            Some(now - Duration::minutes(15) - Duration::seconds(30)),
                            true,
                            None,
                        )],
                    ),
                    make_taskseries(
                        "11",
                        "Buy milk",
                        vec![make_task(
                            "101",
                            Some(now + Duration::days(3) + Duration::hours(12)),
                            true,
                            None,
                        )],
                    ),
                ]),
            },
            RTMLists {
                id: "2".into(),
                taskseries: Some(vec![
                    make_taskseries("20", "Read book", vec![make_task("200", None, false, None)]),
                    make_taskseries(
                        "21",
                        "Archived item",
                        vec![make_task("201", Some(now), true, Some(now))],
                    ),
                ]),
            },
        ]);
        let lists = HashMap::from([
            (
                "1".into(),
                RTMList {
                    id: "1".into(),
                    name: "Work".into(),
                },
            ),
            (
                "2".into(),
                RTMList {
                    id: "2".into(),
                    name: "Personal".into(),
                },
            ),
        ]);

        let mut buf = Buffer::no_color();
        write_task_lists(&mut buf, &all_tasks, &lists, false).unwrap();
        let output = String::from_utf8(buf.into_inner()).unwrap();
        let lines: Vec<&str> = output.lines().collect();

        assert_eq!(lines[0], "#Work");
        assert_eq!(lines[3], "#Personal");

        let expected_col = "15 minutes ago  ".len();
        assert_eq!(lines[1], "15 minutes ago  Pay rent");
        assert_eq!(lines[2].find("Buy milk"), Some(expected_col));
        assert_eq!(lines[4].find("Read book"), Some(expected_col));
        assert_eq!(lines[5].find("Archived item"), Some(expected_col));
        assert!(lines[2].starts_with("3 days  "));
        assert!(lines[4].chars().take(expected_col).all(|c| c == ' '));
        assert!(lines[5].chars().take(expected_col).all(|c| c == ' '));
    }

    #[test]
    fn test_write_task_lists_all_without_due_dates() {
        let all_tasks = make_tasks(vec![RTMLists {
            id: "1".into(),
            taskseries: Some(vec![
                make_taskseries("10", "Task A", vec![make_task("100", None, false, None)]),
                make_taskseries("11", "Task B", vec![make_task("101", None, false, None)]),
            ]),
        }]);
        let lists = HashMap::from([(
            "1".into(),
            RTMList {
                id: "1".into(),
                name: "Someday".into(),
            },
        )]);

        let mut buf = Buffer::no_color();
        write_task_lists(&mut buf, &all_tasks, &lists, false).unwrap();
        let output = String::from_utf8(buf.into_inner()).unwrap();
        assert_eq!(output, "#Someday\n  Task A\n  Task B\n");
    }

    #[test]
    fn test_write_task_lists_multiple_tasks_in_series() {
        let now = Utc::now();
        let all_tasks = make_tasks(vec![RTMLists {
            id: "1".into(),
            taskseries: Some(vec![
                make_taskseries(
                    "10",
                    "Recurring",
                    vec![
                        make_task(
                            "100",
                            Some(now + Duration::days(2) + Duration::hours(12)),
                            true,
                            None,
                        ),
                        make_task(
                            "101",
                            Some(now - Duration::minutes(20) - Duration::seconds(30)),
                            true,
                            None,
                        ),
                    ],
                ),
                make_taskseries(
                    "11",
                    "Single",
                    vec![make_task(
                        "102",
                        Some(now + Duration::days(4) + Duration::hours(12)),
                        true,
                        None,
                    )],
                ),
            ]),
        }]);
        let lists = HashMap::from([(
            "1".into(),
            RTMList {
                id: "1".into(),
                name: "Inbox".into(),
            },
        )]);

        let mut buf = Buffer::no_color();
        write_task_lists(&mut buf, &all_tasks, &lists, false).unwrap();
        let output = String::from_utf8(buf.into_inner()).unwrap();
        let lines: Vec<&str> = output.lines().collect();

        let expected_col = "2 days, 20 minutes ago  ".len();
        assert_eq!(lines[0], "#Inbox");
        assert_eq!(lines[1], "2 days, 20 minutes ago  Recurring");
        assert_eq!(lines[2].find("Single"), Some(expected_col));
        assert!(lines[2].starts_with("4 days  "));
    }

    #[test]
    fn test_write_task_lists_verbose_mode() {
        let due = Utc::now() + Duration::days(5) + Duration::hours(12);
        let all_tasks = make_tasks(vec![RTMLists {
            id: "1".into(),
            taskseries: Some(vec![make_taskseries(
                "42",
                "Check logs",
                vec![make_task("420", Some(due), false, None)],
            )]),
        }]);
        let lists = HashMap::from([(
            "1".into(),
            RTMList {
                id: "1".into(),
                name: "Ops".into(),
            },
        )]);

        let mut buf = Buffer::no_color();
        write_task_lists(&mut buf, &all_tasks, &lists, true).unwrap();
        let output = String::from_utf8(buf.into_inner()).unwrap();
        assert!(output.contains("#Ops\n6 days  Check logs\n"));
        assert!(output.contains("   id: 42\n"));
        assert!(output.contains("   tags: [\"cli\"]\n"));
        assert!(output.contains("    id: 420\n"));
        assert!(output.contains(&format!("    due: {}\n", due.date_naive())));
    }

    #[test]
    fn test_write_task_lists_resets_ansi_colors_without_black_bg() {
        let now = Utc::now();
        let all_tasks = make_tasks(vec![RTMLists {
            id: "1".into(),
            taskseries: Some(vec![make_taskseries(
                "10",
                "Overdue task",
                vec![make_task(
                    "100",
                    Some(now - Duration::minutes(10) - Duration::seconds(30)),
                    true,
                    None,
                )],
            )]),
        }]);
        let lists = HashMap::from([(
            "1".into(),
            RTMList {
                id: "1".into(),
                name: "Alerts".into(),
            },
        )]);

        let mut buf = Buffer::ansi();
        write_task_lists(&mut buf, &all_tasks, &lists, false).unwrap();
        let output = String::from_utf8(buf.into_inner()).unwrap();

        // Overdue segment is followed by an ANSI reset before the padding and task name.
        assert!(output.contains("10 minutes ago\x1b[0m  Overdue task\n"));
        // No hardcoded black background escape (\x1b[40m).
        assert!(!output.contains("\x1b[40m"));
    }
}
