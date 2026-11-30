//! Interactive replies (ADR 0015): the agent's `show` tool on the built-in `ui` server of the
//! gateway, how a view becomes a prompt on each platform (or text where the platform lacks a
//! part), and how a press, a pick or a form becomes the clicker's next message.
//!
//! Views are sent after the answer text. Those with something to answer are kept in the store
//! until [`TTL`], so their buttons outlive restarts; the first answer wins and closes them.
//!
//! `[[command]]` results and notifications carry views too (ADR 0017): the same cards and links,
//! without choices or forms, plus buttons that run a `[[command]]` as the person who presses.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use okbot_core::{
    ButtonStyle, Card, ChannelCaps, Chart, ChartKind, ConversationKey, FieldStyle, Form, FormField,
    Image, InboundEvent, InboundSink as _, Prompt, PromptAnswer, PromptButton, ReplyMode,
    ReplyTarget, Select, SelectOption, SentRef, Series, Tone, ToolCallRecord, ToolDecision, UserId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Shared;
use crate::config::McpCommand;
use crate::gateway::Grant;

/// The gateway path and the server name the agent sees.
pub(crate) const SERVER: &str = "ui";
/// The variable carrying the agent's gateway token for the `ui` server.
pub(crate) const TOKEN_ENV: &str = "OKBOT_UI_TOKEN";
/// How long a view waits for an answer.
const TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// Views one answer may show.
const MAX_VIEWS: usize = 3;
/// Choices of one view (a menu holds 25).
const MAX_CHOICES: usize = 25;
/// Link buttons of one view.
const MAX_LINKS: usize = 3;
/// Rows of a table shown; the rest is counted.
const MAX_ROWS: usize = 15;
/// Characters of the text before the cards, and of one card's text.
const MAX_TEXT: usize = 1000;
const MAX_CARD_TEXT: usize = 1500;
/// Width of the longest bar of a chart.
const BAR_WIDTH: usize = 12;
/// How long drawing a chart may take before it is shown as text (ADR 0016).
const CHART_TIMEOUT: Duration = Duration::from_secs(2);
/// The id of a form button (choices are `b1`…, options `o1`…, links `l1`…, commands `c1`…).
const FORM: &str = "form";
/// The key of a view in a `[[command]]` result: `structuredContent.okbot_view` (ADR 0017).
pub(crate) const ENVELOPE: &str = "okbot_view";
/// Characters of a button's command line.
const MAX_COMMAND_LINE: usize = 200;
/// How long an approval of a pressed command waits.
const APPROVAL_TTL: Duration = Duration::from_secs(10 * 60);
/// How a press's event id starts; a press that confirmed a command starts with [`CONFIRMED`].
const PRESSED: &str = "ui:";
const CONFIRMED: &str = "ui+:";

/// The views one turn's agent asked to show, sent after its answer.
pub(crate) type Shown = Arc<Mutex<Vec<View>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether a turn answering `event` may show views: the room is interactive, the agent can call
/// MCP tools, and the turn is neither an automation's (its data is untrusted, ADR 0013) nor
/// another bot's task (its answer is text for that bot).
pub(crate) fn enabled(shared: &Shared, event: &InboundEvent, restricted: bool) -> bool {
    !restricted
        && !crate::team::is_peer(event)
        && shared.agent.caps().mcp
        && shared
            .config
            .reply_mode(&event.conversation.channel, &event.conversation.room)
            == ReplyMode::Interactive
}

/// The agent's arguments to `show`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShowArgs {
    #[serde(default)]
    text: String,
    #[serde(default)]
    cards: Vec<CardArgs>,
    #[serde(default)]
    choices: Vec<ChoiceArgs>,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    form: Option<FormArgs>,
    #[serde(default)]
    links: Vec<Link>,
    /// Buttons that open an app's page for whoever presses them (ADR 0019).
    #[serde(default)]
    apps: Vec<AppArgs>,
}

/// An app button as the agent or a program writes it: an installed app and one of its views.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppArgs {
    #[serde(default)]
    label: Option<String>,
    app: String,
    #[serde(default)]
    view: Option<String>,
    #[serde(default)]
    params: BTreeMap<String, String>,
}

/// At most this many app buttons per view.
const MAX_APPS: usize = 2;

impl AppArgs {
    /// The button, checked for shape; whether the app and view exist is checked against the
    /// installed apps ([`crate::apps::check_view`]).
    fn button(self) -> Result<AppButton, String> {
        if !okbot_core::valid_app_name(&self.app) {
            return Err(format!("app {:?}: not an app name", self.app));
        }
        let view = self.view.unwrap_or_default();
        if !(view.is_empty() || view.starts_with('/')) || view.len() > 64 {
            return Err(format!("app view {view:?}: a path such as /open"));
        }
        if self.params.len() > 5 {
            return Err("an app button has at most 5 params".into());
        }
        for (k, v) in &self.params {
            too_long("app param", k, 32)?;
            too_long("app param value", v, 100)?;
        }
        let label = self.label.unwrap_or_default();
        too_long("app button label", &label, 80)?;
        Ok(AppButton {
            label,
            app: self.app,
            view,
            params: self.params,
        })
    }
}

/// A view from a program (ADR 0017): a `[[command]]`'s tool or a notification's caller. No
/// choices or forms (their answers would go to the agent); buttons run `[[command]]`s.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewArgs {
    #[serde(default)]
    text: String,
    #[serde(default)]
    cards: Vec<CardArgs>,
    #[serde(default)]
    buttons: Vec<ButtonArgs>,
    #[serde(default)]
    links: Vec<Link>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ButtonArgs {
    #[serde(default)]
    label: String,
    /// `/name args…` of a `[[command]]`.
    #[serde(default)]
    command: Option<String>,
    /// Or an app to open (ADR 0019), with `view` and `params`.
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    view: Option<String>,
    #[serde(default)]
    params: BTreeMap<String, String>,
    #[serde(default)]
    style: Option<ButtonStyle>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CardArgs {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    tone: Tone,
    #[serde(default)]
    text: String,
    #[serde(default)]
    fields: Vec<FieldArgs>,
    #[serde(default)]
    table: Option<TableArgs>,
    #[serde(default)]
    chart: Option<ChartArgs>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldArgs {
    label: String,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TableArgs {
    #[serde(default)]
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChartArgs {
    #[serde(default)]
    kind: ChartKind,
    #[serde(default)]
    unit: Option<String>,
    /// One series: a value per label.
    #[serde(default)]
    points: Vec<PointArgs>,
    /// Several series: the labels, then the series' values in that order.
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    series: Vec<SeriesArgs>,
    #[serde(default)]
    highlight: Option<String>,
    #[serde(default)]
    locale: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SeriesArgs {
    #[serde(default)]
    name: Option<String>,
    values: Vec<Option<f64>>,
}

impl ChartArgs {
    /// The chart, checked against the limits of its kind.
    fn chart(&self, tone: Tone) -> Result<Chart, String> {
        let (labels, series): (Vec<String>, Vec<Series>) =
            match (self.points.is_empty(), self.series.is_empty()) {
                (false, true) if self.labels.is_empty() => (
                    self.points
                        .iter()
                        .map(|p| p.label.trim().to_string())
                        .collect(),
                    vec![Series {
                        name: None,
                        values: self.points.iter().map(|p| Some(p.value)).collect(),
                    }],
                ),
                (true, false) => (
                    self.labels.iter().map(|l| l.trim().to_string()).collect(),
                    self.series
                        .iter()
                        .map(|s| Series {
                            name: s.name.clone(),
                            values: s.values.clone(),
                        })
                        .collect(),
                ),
                _ => return Err("a chart has either points, or labels and series".into()),
            };
        let highlight = match &self.highlight {
            None => None,
            Some(h) => Some(
                labels
                    .iter()
                    .position(|l: &String| l == h.trim())
                    .ok_or("the highlight must be one of the chart's labels")?,
            ),
        };
        let chart = Chart {
            kind: self.kind,
            title: None,
            unit: self.unit.clone().filter(|u| !u.trim().is_empty()),
            labels,
            series,
            highlight,
            tone,
            locale: self.locale.clone(),
        };
        chart.validate()?;
        Ok(chart)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PointArgs {
    label: String,
    value: f64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ChoiceArgs {
    Label(String),
    Full {
        label: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        style: Option<ButtonStyle>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormArgs {
    #[serde(default)]
    button: Option<String>,
    title: String,
    fields: Vec<FormFieldArgs>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormFieldArgs {
    label: String,
    #[serde(default)]
    multiline: bool,
    #[serde(default = "yes")]
    required: bool,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    value: Option<String>,
}

fn yes() -> bool {
    true
}

/// A view as the agent described it, in canonical Markdown: what [`build`] turns into a prompt
/// for one platform.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct View {
    text: String,
    cards: Vec<ViewCard>,
    choices: Vec<Choice>,
    placeholder: Option<String>,
    form: Option<ViewForm>,
    links: Vec<Link>,
    /// Buttons that run a `[[command]]` (never from the agent).
    #[serde(default)]
    commands: Vec<CommandButton>,
    /// Buttons that open an app, each presser with their own link (ADR 0019).
    #[serde(default)]
    apps: Vec<AppButton>,
    /// Who may press; anyone when empty.
    #[serde(default)]
    allowed: Vec<UserId>,
}

/// A button that opens a view of an app for whoever presses it (ADR 0019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AppButton {
    pub(crate) label: String,
    /// An installed app.
    pub(crate) app: String,
    /// One of its declared views.
    pub(crate) view: String,
    /// Parameters the view declares.
    #[serde(default)]
    pub(crate) params: BTreeMap<String, String>,
}

/// A button that runs a `[[command]]` as the person who presses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CommandButton {
    label: String,
    /// The command line, `/name args…`.
    command: String,
    style: ButtonStyle,
    /// The press is the approval `[[mcp]] confirm` asks for: the command then runs as typed by
    /// the person who pressed the first button, not by the approver.
    #[serde(default)]
    approval: Option<Approval>,
}

/// Whose pressed command an approval is for, and who may give it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Approval {
    /// The person who pressed the button that asked.
    pub(crate) run_as: okbot_core::UserRef,
    /// `confirm_by = "admins"`: the channel's admins approve; else the presser.
    pub(crate) admins: bool,
}

impl Approval {
    fn by(&self) -> crate::config::ConfirmBy {
        if self.admins {
            crate::config::ConfirmBy::Admins
        } else {
            crate::config::ConfirmBy::Requester
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ViewCard {
    title: Option<String>,
    tone: Tone,
    /// Text, fields and table.
    markdown: String,
    chart: Option<Chart>,
}

impl ViewCard {
    /// The body in chat lines, with the chart as text unless it is shown as a picture.
    fn body(&self, chart_as_text: bool) -> String {
        let chart = self
            .chart
            .as_ref()
            .filter(|_| chart_as_text)
            .map(chart_markdown)
            .unwrap_or_default();
        [self.markdown.as_str(), chart.as_str()]
            .into_iter()
            .filter(|b| !b.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Choice {
    label: String,
    description: Option<String>,
    style: ButtonStyle,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ViewForm {
    button: String,
    form: Form,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    label: String,
    url: String,
}

/// Field labels that ask for a secret: a form's values reach the agent and the history. Words
/// in scripts with spaces match whole words; Japanese, written without spaces, matches anywhere
/// ([`JA_SECRET_WORDS`]). A backstop only: the agent is told never to ask.
const SECRET_WORDS: [&str; 22] = [
    "password",
    "passcode",
    "passphrase",
    "mật khẩu",
    "mật mã",
    "otp",
    "token",
    "api key",
    "secret",
    "cvv",
    "cvc",
    "pin",
    "card number",
    "số thẻ",
    "mã xác",
    "private key",
    "seed phrase",
    "recovery phrase",
    "mnemonic",
    "security code",
    "khóa bí mật",
    "khoá bí mật",
];

const JA_SECRET_WORDS: [&str; 9] = [
    "パスワード",
    "暗証番号",
    "パスコード",
    "ワンタイム",
    "認証コード",
    "セキュリティコード",
    "秘密鍵",
    "トークン",
    "カード番号",
];

fn asks_secret(label: &str) -> bool {
    let label = label.to_lowercase();
    JA_SECRET_WORDS.iter().any(|w| label.contains(w))
        || SECRET_WORDS.iter().any(|w| {
            label
                .split(|c: char| !c.is_alphanumeric() && c != ' ')
                .any(|part| part.trim() == *w)
                || (w.contains(' ') && label.contains(w))
                || label.split_whitespace().any(|word| word == *w)
        })
}

fn too_long(what: &str, text: &str, max: usize) -> Result<(), String> {
    if text.chars().count() > max {
        Err(format!("{what}: at most {max} characters"))
    } else {
        Ok(())
    }
}

/// A cell of a table as text.
fn cell(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A number without needless decimals.
fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

impl CardArgs {
    /// The card's body: text, then fields and a table, each in chat lines.
    fn markdown(&self) -> String {
        let mut out = self.text.trim().to_string();
        let mut add = |block: String| {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&block);
        };
        if !self.fields.is_empty() {
            let lines: Vec<String> = self
                .fields
                .iter()
                .map(|f| format!("**{}:** {}", f.label.trim(), f.value.trim()))
                .collect();
            add(lines.join("\n"));
        }
        if let Some(table) = &self.table {
            let mut lines = Vec::new();
            if !table.columns.is_empty() && table.columns.len() <= 4 {
                lines.push(format!("-# {}", table.columns.join(" · ")));
            }
            for row in table.rows.iter().take(MAX_ROWS) {
                let mut cells = row.iter().map(cell);
                let first = cells.next().unwrap_or_default();
                let rest: Vec<String> = cells.collect();
                let mut line = format!("• **{first}**");
                for c in rest {
                    let _ = write!(line, " · {c}");
                }
                lines.push(line);
            }
            if table.rows.len() > MAX_ROWS {
                lines.push(format!("… {} more rows", table.rows.len() - MAX_ROWS));
            }
            add(lines.join("\n"));
        }
        out
    }
}

/// A chart in chat lines: one bar of `▇` per label, or a value per series.
fn chart_markdown(chart: &Chart) -> String {
    let unit = chart
        .unit
        .as_deref()
        .map(|u| format!(" {u}"))
        .unwrap_or_default();
    let value = |v: &Option<f64>| v.map_or_else(|| "—".to_string(), number);
    let mut lines = Vec::new();
    if let [series] = chart.series.as_slice() {
        let max = series
            .values
            .iter()
            .flatten()
            .map(|v| v.abs())
            .fold(0.0_f64, f64::max);
        for (label, v) in chart.labels.iter().zip(&series.values).take(MAX_ROWS) {
            let Some(v) = v else {
                lines.push(format!("{label} —"));
                continue;
            };
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )] // a width from 0 to BAR_WIDTH
            let width = if max > 0.0 {
                ((v.abs() / max) * BAR_WIDTH as f64).round() as usize
            } else {
                0
            };
            let bar = "▇".repeat(width.max(1));
            lines.push(format!("{label} `{bar}` {}{unit}", number(*v)));
        }
    } else {
        let names: Vec<&str> = chart
            .series
            .iter()
            .map(|s| s.name.as_deref().unwrap_or_default())
            .collect();
        lines.push(format!("-# {}{unit}", names.join(" · ")));
        for (i, label) in chart.labels.iter().enumerate().take(MAX_ROWS) {
            let mut line = format!("• **{label}**");
            for s in &chart.series {
                let _ = write!(line, " · {}", value(&s.values[i]));
            }
            lines.push(line);
        }
    }
    if chart.labels.len() > MAX_ROWS {
        lines.push(format!("… {} more", chart.labels.len() - MAX_ROWS));
    }
    lines.join("\n")
}

/// The command line a button runs: one line, `/name …` of one of `commands`.
fn check_links(links: &[Link]) -> Result<(), String> {
    if links.len() > MAX_LINKS {
        return Err(format!("at most {MAX_LINKS} links"));
    }
    for l in links {
        too_long("link label", &l.label, 80)?;
        if l.label.trim().is_empty()
            || !l.url.starts_with("https://")
            || l.url.len() > 512
            || l.url.contains(char::is_whitespace)
        {
            return Err("links need a label and an https URL".into());
        }
    }
    Ok(())
}

fn command_line(line: &str, commands: &[McpCommand]) -> Result<String, String> {
    let line = line.trim();
    if line.contains(['\n', '\r']) || line.chars().count() > MAX_COMMAND_LINE {
        return Err(format!(
            "a button's command is one line of at most {MAX_COMMAND_LINE} characters"
        ));
    }
    // A built-in always wins over a `[[command]]` of the same name, so it is refused too.
    if crate::mcp_command::find_in(commands, line).is_none()
        || crate::command::Command::parse(line).is_some()
    {
        return Err(format!(
            "button command {line:?}: not a [[command]] this view may run"
        ));
    }
    Ok(line.to_string())
}

/// The view of a tool's result (ADR 0017), only ever from `structuredContent.okbot_view`: a text
/// is never read as a view, since it may repeat what a third party wrote. `None` without one.
pub(crate) fn carried(
    structured: Option<&Value>,
    commands: &[McpCommand],
) -> Option<Result<View, String>> {
    let value = structured?.get(ENVELOPE)?.clone();
    Some(View::from_json(value, commands))
}

impl View {
    /// A view a program sent (ADR 0017), checked as the agent's are; its buttons may run only
    /// `commands`.
    pub(crate) fn from_json(value: Value, commands: &[McpCommand]) -> Result<Self, String> {
        let args: ViewArgs =
            serde_json::from_value(value).map_err(|e| format!("invalid view: {e}"))?;
        if args.buttons.len() + args.links.len() > okbot_core::MAX_BUTTONS {
            return Err(format!(
                "at most {} buttons and links together",
                okbot_core::MAX_BUTTONS
            ));
        }
        let mut buttons: Vec<CommandButton> = Vec::new();
        let mut apps = Vec::new();
        for b in args.buttons {
            match (b.command, b.app) {
                (Some(command), None) => {
                    if b.label.trim().is_empty() {
                        return Err("button labels must not be empty".into());
                    }
                    too_long("button label", &b.label, 80)?;
                    if buttons.iter().any(|c| c.label == b.label) {
                        return Err(format!("button {:?} is listed twice", b.label));
                    }
                    buttons.push(CommandButton {
                        command: command_line(&command, commands)?,
                        label: b.label,
                        style: b.style.unwrap_or(ButtonStyle::Secondary),
                        approval: None,
                    });
                }
                (None, Some(app)) => apps.push(AppArgs {
                    label: Some(b.label).filter(|l| !l.trim().is_empty()),
                    app,
                    view: b.view,
                    params: b.params,
                }),
                _ => {
                    return Err(
                        "a button has either `command` (a [[command]]) or `app` (ADR 0019)".into(),
                    );
                }
            }
        }
        Self::checked(
            ShowArgs {
                text: args.text,
                cards: args.cards,
                choices: Vec::new(),
                placeholder: None,
                form: None,
                links: args.links,
                apps,
            },
            buttons,
        )
    }

    /// Asks to approve `line`, pressed by `approval.run_as`: one button that runs it as typed by
    /// them, pressed only by `allowed` (checked again against the current lists at the press).
    pub(crate) fn confirmation(
        text: String,
        line: &str,
        approval: Approval,
        allowed: Vec<UserId>,
    ) -> Self {
        Self {
            text,
            cards: Vec::new(),
            choices: Vec::new(),
            placeholder: None,
            form: None,
            links: Vec::new(),
            commands: vec![CommandButton {
                label: "Run".into(),
                command: line.to_string(),
                style: ButtonStyle::Danger,
                approval: Some(approval),
            }],
            apps: Vec::new(),
            allowed,
        }
    }

    /// A line and buttons that run workspace digest actions (`/workspace accept …`, ADR 0022);
    /// anyone the bot answers in the group may press them.
    pub(crate) fn actions(text: String, buttons: Vec<(String, String)>) -> Self {
        Self {
            text,
            cards: Vec::new(),
            choices: Vec::new(),
            placeholder: None,
            form: None,
            links: Vec::new(),
            commands: buttons
                .into_iter()
                .enumerate()
                .map(|(i, (label, command))| CommandButton {
                    label,
                    command,
                    style: if i == 0 {
                        ButtonStyle::Primary
                    } else {
                        ButtonStyle::Secondary
                    },
                    approval: None,
                })
                .collect(),
            apps: Vec::new(),
            allowed: Vec::new(),
        }
    }

    /// Its app buttons, for [`crate::apps::check_view`] to fill in and check.
    pub(crate) fn apps_mut(&mut self) -> &mut Vec<AppButton> {
        &mut self.apps
    }

    /// A line and links to open, as link buttons where the platform has them.
    pub(crate) fn links(text: String, links: Vec<(String, String)>) -> Self {
        Self {
            text,
            cards: Vec::new(),
            choices: Vec::new(),
            placeholder: None,
            form: None,
            links: links
                .into_iter()
                .map(|(label, url)| Link { label, url })
                .collect(),
            commands: Vec::new(),
            apps: Vec::new(),
            allowed: Vec::new(),
        }
    }

    /// A line and a button that opens an app for whoever presses it (ADR 0019).
    #[cfg(test)]
    pub(crate) fn app(text: String, button: AppButton) -> Self {
        Self::app_buttons(text, vec![button])
    }

    /// Lines and buttons that open an app for whoever presses them (ADR 0019).
    pub(crate) fn app_buttons(text: String, buttons: Vec<AppButton>) -> Self {
        Self {
            text,
            cards: Vec::new(),
            choices: Vec::new(),
            placeholder: None,
            form: None,
            links: Vec::new(),
            commands: Vec::new(),
            apps: buttons,
            allowed: Vec::new(),
        }
    }

    /// Checks the agent's arguments; the error tells it what to change.
    fn from_args(args: ShowArgs) -> Result<Self, String> {
        Self::checked(args, Vec::new())
    }

    fn checked(args: ShowArgs, commands: Vec<CommandButton>) -> Result<Self, String> {
        too_long("text", &args.text, MAX_TEXT)?;
        if args.cards.len() > okbot_core::MAX_CARDS {
            return Err(format!("at most {} cards", okbot_core::MAX_CARDS));
        }
        let mut cards = Vec::new();
        for c in &args.cards {
            let chart = c.chart.as_ref().map(|a| a.chart(c.tone)).transpose()?;
            let card = ViewCard {
                title: c.title.clone().filter(|t| !t.trim().is_empty()),
                tone: c.tone,
                markdown: c.markdown(),
                chart,
            };
            let markdown = card.body(true);
            too_long(
                "card text with its fields, table and chart",
                &markdown,
                MAX_CARD_TEXT,
            )?;
            if let Some(title) = &c.title {
                too_long("card title", title, 100)?;
            }
            if markdown.is_empty() && c.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
                return Err("a card needs a title or content".into());
            }
            cards.push(card);
        }
        if args.choices.len() > MAX_CHOICES || args.choices.len() == 1 {
            return Err(format!(
                "choices: 2 to {MAX_CHOICES} (a single action is a choice too: add the alternative)"
            ));
        }
        let mut choices = Vec::new();
        for c in args.choices {
            let (label, description, style) = match c {
                ChoiceArgs::Label(label) => (label, None, None),
                ChoiceArgs::Full {
                    label,
                    description,
                    style,
                } => (label, description, style),
            };
            if label.trim().is_empty() {
                return Err("choice labels must not be empty".into());
            }
            too_long("choice label", &label, 80)?;
            if let Some(d) = &description {
                too_long("choice description", d, 100)?;
            }
            if choices.iter().any(|c: &Choice| c.label == label) {
                return Err(format!("choice {label:?} is listed twice"));
            }
            choices.push(Choice {
                label,
                description,
                style: style.unwrap_or(ButtonStyle::Secondary),
            });
        }
        if let Some(p) = &args.placeholder {
            too_long("placeholder", p, 150)?;
        }
        let form = args.form.map(ViewForm::from_args).transpose()?;
        if args.apps.len() > MAX_APPS {
            return Err(format!("at most {MAX_APPS} app buttons"));
        }
        let apps = args
            .apps
            .into_iter()
            .map(AppArgs::button)
            .collect::<Result<Vec<_>, _>>()?;
        check_links(&args.links)?;
        let view = Self {
            text: args.text.trim().to_string(),
            cards,
            choices,
            placeholder: args.placeholder,
            form,
            links: args.links,
            commands,
            apps,
            allowed: Vec::new(),
        };
        if view.text.is_empty()
            && view.cards.is_empty()
            && view.choices.is_empty()
            && view.form.is_none()
            && view.links.is_empty()
            && view.commands.is_empty()
            && view.apps.is_empty()
        {
            return Err("nothing to show".into());
        }
        Ok(view)
    }

    /// The form's fields as text (for the history, and platforms without forms).
    fn form_markdown(form: &ViewForm) -> String {
        let fields: Vec<String> = form
            .form
            .fields
            .iter()
            .map(|f| {
                let mut line = format!("- {}", f.label);
                if !f.required {
                    line.push_str(" (optional)");
                }
                if let Some(v) = &f.value {
                    let _ = write!(line, ": {v}");
                }
                line
            })
            .collect();
        format!("**{}**\n{}", form.form.title, fields.join("\n"))
    }

    fn card_markdown(card: &ViewCard) -> String {
        let mut out = String::new();
        if let Some(title) = &card.title {
            let emoji = card.tone.emoji();
            let _ = write!(
                out,
                "**{}{}{title}**",
                emoji,
                if emoji.is_empty() { "" } else { " " }
            );
        }
        let body = card.body(true);
        if !body.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&body);
        }
        out
    }

    fn choices_markdown(&self) -> String {
        self.choices
            .iter()
            .enumerate()
            .map(|(i, c)| match &c.description {
                Some(d) => format!("{}. {} — {d}", i + 1, c.label),
                None => format!("{}. {}", i + 1, c.label),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Command buttons as the commands to type.
    fn commands_markdown(&self) -> String {
        self.commands
            .iter()
            .map(|c| {
                let line = c.command.replace('`', "'");
                if c.approval.is_some() {
                    format!("Send `{line}` to run it.")
                } else {
                    format!("- {}: `{line}`", c.label)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Under native command buttons: the command each one runs, so a label cannot hide it.
    /// (An approval's own text names its command.)
    fn commands_note(&self) -> String {
        let lines: Vec<String> = self
            .commands
            .iter()
            .filter(|c| c.approval.is_none())
            .map(|c| format!("`{}`", c.command.replace('`', "'")))
            .collect();
        if lines.is_empty() {
            String::new()
        } else {
            format!("-# Buttons run: {}", lines.join(" · "))
        }
    }

    /// App buttons where the platform cannot answer a presser privately: the command that gets a
    /// link in a direct chat.
    fn apps_markdown(&self) -> String {
        self.apps
            .iter()
            .map(|a| {
                format!(
                    "- {}: send `/app {}` to me in a direct chat",
                    a.label, a.app
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn links_markdown(&self) -> String {
        self.links
            .iter()
            .map(|l| format!("- {}: {}", l.label, l.url))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Everything as chat text: what the history keeps, so later turns know what was shown.
    pub(crate) fn markdown(&self) -> String {
        let mut blocks = vec![self.text.clone()];
        blocks.extend(self.cards.iter().map(Self::card_markdown));
        blocks.push(self.choices_markdown());
        blocks.extend(self.form.iter().map(Self::form_markdown));
        blocks.push(self.commands_markdown());
        blocks.push(self.apps_markdown());
        blocks.push(self.links_markdown());
        join(blocks)
    }
}

fn join(blocks: Vec<String>) -> String {
    blocks
        .into_iter()
        .filter(|b| !b.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl ViewForm {
    fn from_args(args: FormArgs) -> Result<Self, String> {
        let button = args.button.unwrap_or_else(|| args.title.clone());
        too_long("form button", &button, 80)?;
        too_long("form title", &args.title, 45)?;
        if args.title.trim().is_empty() {
            return Err("a form needs a title".into());
        }
        if args.fields.is_empty() || args.fields.len() > okbot_core::MAX_FIELDS {
            return Err(format!("a form has 1 to {} fields", okbot_core::MAX_FIELDS));
        }
        let mut fields = Vec::new();
        for (i, f) in args.fields.into_iter().enumerate() {
            if f.label.trim().is_empty() {
                return Err("form fields need a label".into());
            }
            too_long("field label", &f.label, 45)?;
            if asks_secret(&f.label) {
                return Err(format!(
                    "field {:?}: never ask for passwords, codes, tokens or card numbers in a form; \
                     what people type here reaches you and the chat history",
                    f.label
                ));
            }
            if let Some(p) = &f.placeholder {
                too_long("field placeholder", p, 100)?;
            }
            if let Some(v) = &f.value {
                too_long("field value", v, 4000)?;
            }
            fields.push(FormField {
                id: format!("f{}", i + 1),
                label: f.label,
                style: if f.multiline {
                    FieldStyle::Paragraph
                } else {
                    FieldStyle::Short
                },
                required: f.required,
                placeholder: f.placeholder,
                min_len: None,
                max_len: Some(if f.multiline { 4000 } else { 1000 }),
                value: f.value,
            });
        }
        Ok(Self {
            button,
            form: Form {
                title: args.title,
                fields,
            },
        })
    }
}

/// A view made for one channel: messages sent before it, then the prompt (or nothing more when
/// the platform shows none of it natively: then everything is in `lead`).
struct Built {
    lead: Vec<okbot_core::RenderedMessage>,
    prompt: Option<Prompt>,
}

/// The id of a view: the key of its row and the only unguessable part of a button's id.
fn short_id() -> String {
    format!("v{}", hex::encode(rand::random::<[u8; 16]>()))
}

/// What of a view a platform shows natively.
#[derive(Clone, Copy)]
struct Native {
    cards: bool,
    buttons: bool,
    select: bool,
    form: bool,
    links: bool,
    commands: bool,
    apps: bool,
}

impl Native {
    fn of(view: &View, ui: okbot_core::UiCaps) -> Self {
        let links = ui.buttons && !view.links.is_empty();
        let form = ui.buttons && ui.forms && view.form.is_some();
        let commands = ui.buttons && !view.commands.is_empty();
        // A press must be answered to the presser alone: their link is theirs.
        let apps = ui.buttons && ui.private_reply && !view.apps.is_empty();
        let n = view.choices.len();
        let extra = if links { view.links.len() } else { 0 }
            + usize::from(form)
            + if commands { view.commands.len() } else { 0 }
            + if apps { view.apps.len() } else { 0 };
        let buttons = ui.buttons && n > 0 && n + extra <= okbot_core::MAX_BUTTONS;
        Self {
            cards: ui.cards && !view.cards.is_empty(),
            buttons,
            select: !buttons && ui.select && n >= 2,
            form,
            links,
            commands,
            apps,
        }
    }

    fn any(self) -> bool {
        self.cards
            || self.buttons
            || self.select
            || self.form
            || self.links
            || self.commands
            || self.apps
    }
}

/// Makes `view` for a channel with `caps`: what the platform shows natively goes into a prompt,
/// the rest into its text. `image` is a card's chart drawn as a picture, by card index.
fn build(
    renderer: &dyn okbot_core::Renderer,
    view: &View,
    caps: &ChannelCaps,
    image: Option<(usize, Image)>,
) -> Built {
    let native = Native::of(view, caps.ui);
    let mut text = vec![view.text.clone()];
    if !native.cards {
        text.extend(view.cards.iter().map(View::card_markdown));
    }
    if !native.buttons && !native.select {
        text.push(view.choices_markdown());
    }
    if !native.form {
        text.extend(view.form.iter().map(View::form_markdown));
    }
    text.push(if native.commands {
        view.commands_note()
    } else {
        view.commands_markdown()
    });
    if !native.apps {
        text.push(view.apps_markdown());
    }
    if !native.links {
        text.push(view.links_markdown());
    }
    let markdown = join(text);
    let mut lead = if markdown.is_empty() {
        Vec::new()
    } else {
        renderer.render(&markdown, caps)
    };
    if !native.any() {
        return Built { lead, prompt: None };
    }
    // Long text goes first; the prompt carries its last part.
    let mut text = lead.pop().map(|m| m.text).unwrap_or_default();
    if text.is_empty() && !native.cards {
        // Some platforms need text with their buttons.
        text = view.placeholder.clone().unwrap_or_else(|| "👇".into());
    }
    let mut prompt = Prompt {
        id: short_id(),
        text,
        allowed: view.allowed.clone(),
        ..Prompt::default()
    };
    if native.cards {
        let mut image = image;
        prompt.cards = view
            .cards
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let image = image.take_if(|(at, _)| *at == i).map(|(_, image)| image);
                let body = c.body(image.is_none());
                Card {
                    title: c.title.clone(),
                    tone: c.tone,
                    text: renderer
                        .render(&body, caps)
                        .into_iter()
                        .map(|m| m.text)
                        .collect::<Vec<_>>()
                        .join("\n"),
                    image,
                }
            })
            .collect();
    }
    actions(&mut prompt, view, native);
    Built {
        lead,
        prompt: Some(prompt),
    }
}

/// Adds the view's choices (as buttons or a menu), form and links to `prompt`, as far as the
/// platform shows them.
fn actions(prompt: &mut Prompt, view: &View, native: Native) {
    if native.buttons {
        prompt
            .buttons
            .extend(view.choices.iter().enumerate().map(|(i, c)| PromptButton {
                id: format!("b{}", i + 1),
                label: c.label.clone(),
                style: c.style,
                form: None,
                url: None,
                launch: false,
            }));
    }
    if native.select {
        prompt.select = Some(Select {
            placeholder: view.placeholder.clone().unwrap_or_else(|| "…".into()),
            options: view
                .choices
                .iter()
                .enumerate()
                .map(|(i, c)| SelectOption {
                    id: format!("o{}", i + 1),
                    label: c.label.clone(),
                    description: c.description.clone(),
                })
                .collect(),
        });
    }
    if let Some(f) = view.form.as_ref().filter(|_| native.form) {
        prompt.buttons.push(PromptButton {
            id: FORM.into(),
            label: f.button.clone(),
            style: ButtonStyle::Primary,
            form: Some(f.form.clone()),
            url: None,
            launch: false,
        });
    }
    if native.commands {
        prompt
            .buttons
            .extend(view.commands.iter().enumerate().map(|(i, c)| PromptButton {
                id: format!("c{}", i + 1),
                label: c.label.clone(),
                style: c.style,
                form: None,
                url: None,
                launch: false,
            }));
    }
    if native.apps {
        prompt
            .buttons
            .extend(view.apps.iter().enumerate().map(|(i, a)| PromptButton {
                id: format!("a{}", i + 1),
                label: a.label.clone(),
                style: ButtonStyle::Primary,
                form: None,
                url: None,
                launch: true,
            }));
    }
    if native.links {
        prompt
            .buttons
            .extend(view.links.iter().enumerate().map(|(i, l)| PromptButton {
                id: format!("l{}", i + 1),
                label: l.label.clone(),
                style: ButtonStyle::Secondary,
                form: None,
                url: Some(l.url.clone()),
                launch: false,
            }));
    }
}

/// A view waiting for an answer, as kept in the store.
#[derive(Debug, Serialize, Deserialize)]
struct State {
    /// The prompt as shown (adapters that restarted get it back).
    prompt: Prompt,
    /// What each answer id says: a choice's label.
    labels: BTreeMap<String, String>,
    /// The form behind the form button.
    form: Option<Form>,
    /// What each command button runs.
    #[serde(default)]
    commands: BTreeMap<String, CommandButton>,
    /// What each app button opens.
    #[serde(default)]
    apps: BTreeMap<String, AppButton>,
    conversation: ConversationKey,
    is_direct: bool,
    sent: SentRef,
}

/// The views a turn's agent asked to show (none when the room is not interactive).
pub(crate) fn take(shown: Option<Shown>) -> Vec<View> {
    shown
        .map(|v| std::mem::take(&mut *lock(&v)))
        .unwrap_or_default()
}

/// Sends the views of a turn after its answer. Failures fall back to text, then to a log line.
pub(crate) async fn send(shared: &Shared, event: &InboundEvent, views: &[View]) {
    let to = crate::dispatch::target(event);
    for view in views {
        if let Err(error) = deliver(shared, &to, event.is_direct, view).await {
            tracing::error!(%error, "cannot send a view as text");
        }
    }
}

/// Sends one view to `to` (a direct chat when `is_direct`), as text when the platform refuses
/// it. Returns the messages sent.
pub(crate) async fn deliver(
    shared: &Shared,
    to: &ReplyTarget,
    is_direct: bool,
    view: &View,
) -> Result<Vec<okbot_core::MessageId>, okbot_core::ChannelError> {
    let Some(channel) = shared.channels.get(&to.conversation.channel) else {
        return Err(okbot_core::ChannelError::Unsupported("channel not running"));
    };
    let image = chart_image(shared, view, channel.caps()).await;
    let built = build(shared.renderer.as_ref(), view, channel.caps(), image);
    let checked = match &built.prompt {
        Some(prompt) => prompt.validate(),
        None => Ok(()),
    };
    let error = match checked {
        Ok(()) => match show(shared, to, is_direct, view, built).await {
            Ok(sent) => return Ok(sent),
            Err(error) => error.to_string(),
        },
        Err(error) => error,
    };
    tracing::warn!(%error, "an interactive view failed; sending it as text");
    let mut sent = Vec::new();
    for part in shared.renderer.render(&view.markdown(), channel.caps()) {
        sent.push(channel.send(to, &part).await?.message_id);
    }
    Ok(sent)
}

/// The first card chart of `view` drawn as a picture, when the bot draws charts and the channel
/// shows cards with pictures. A chart that cannot be drawn in time stays text.
async fn chart_image(shared: &Shared, view: &View, caps: &ChannelCaps) -> Option<(usize, Image)> {
    let charts = shared.charts.clone()?;
    if !(caps.ui.cards && caps.ui.images) {
        return None;
    }
    let (at, chart) = view
        .cards
        .iter()
        .enumerate()
        .find_map(|(i, c)| c.chart.clone().map(|chart| (i, chart)))?;
    let drawing = tokio::task::spawn_blocking(move || charts.render(&chart));
    match tokio::time::timeout(CHART_TIMEOUT, drawing).await {
        Ok(Ok(Ok(image))) => Some((at, image)),
        Ok(Ok(Err(error))) => {
            tracing::info!(%error, "a chart is shown as text");
            None
        }
        Ok(Err(error)) => {
            tracing::error!(%error, "drawing a chart failed");
            None
        }
        Err(_) => {
            tracing::warn!("drawing a chart took too long; it is shown as text");
            None
        }
    }
}

async fn show(
    shared: &Shared,
    to: &ReplyTarget,
    is_direct: bool,
    view: &View,
    built: Built,
) -> Result<Vec<okbot_core::MessageId>, okbot_core::ChannelError> {
    let Some(channel) = shared.channels.get(&to.conversation.channel) else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    for part in &built.lead {
        ids.push(channel.send(to, part).await?.message_id);
    }
    let Some(prompt) = built.prompt else {
        return Ok(ids);
    };
    let sent = channel.prompt(to, &prompt).await?;
    ids.push(sent.message_id.clone());
    if !prompt.is_answerable() {
        return Ok(ids);
    }
    let mut labels: BTreeMap<String, String> = BTreeMap::new();
    for (i, c) in view.choices.iter().enumerate() {
        labels.insert(format!("b{}", i + 1), c.label.clone());
        labels.insert(format!("o{}", i + 1), c.label.clone());
    }
    let commands = view
        .commands
        .iter()
        .enumerate()
        .map(|(i, c)| (format!("c{}", i + 1), c.clone()))
        .collect();
    let apps = view
        .apps
        .iter()
        .enumerate()
        .map(|(i, a)| (format!("a{}", i + 1), a.clone()))
        .collect();
    let state = State {
        form: view.form.as_ref().map(|f| f.form.clone()),
        prompt,
        labels,
        commands,
        apps,
        conversation: to.conversation.clone(),
        is_direct,
        sent,
    };
    // An approval is a decision about now, not about next week.
    let ttl = if view.commands.iter().any(|c| c.approval.is_some()) {
        APPROVAL_TTL
    } else {
        TTL
    };
    let expires = shared.clock.now()
        + jiff::SignedDuration::try_from(ttl).unwrap_or(jiff::SignedDuration::MAX);
    let data =
        serde_json::to_string(&state).map_err(|e| okbot_core::ChannelError::Failed(e.into()))?;
    if let Err(error) = shared.store.put_view(&state.prompt.id, data, expires).await {
        // Shown but not answerable: its presses find nothing. Typing still works.
        tracing::error!(%error, "cannot keep an interactive view");
    }
    tracing::info!(prompt = %state.prompt.id, "interactive view shown");
    Ok(ids)
}

/// The prompt of a view still waiting in `conversation`'s room, for a channel that restarted
/// since it showed it.
pub(crate) async fn lookup(
    shared: &Shared,
    id: &str,
    conversation: &ConversationKey,
) -> Option<Prompt> {
    let data = shared
        .store
        .view(id, shared.clock.now())
        .await
        .ok()
        .flatten()?;
    serde_json::from_str::<State>(&data)
        .ok()
        .filter(|s| {
            s.conversation.channel == conversation.channel
                && s.conversation.room == conversation.room
        })
        .map(|s| s.prompt)
}

/// The app button pressed in `answer`, with where its view is and whether that is a direct chat.
/// The view stays: every presser gets their own link (ADR 0019).
pub(crate) async fn launch_target(
    shared: &Shared,
    answer: &PromptAnswer,
) -> Option<(AppButton, ConversationKey, bool)> {
    let data = shared
        .store
        .view(&answer.prompt, shared.clock.now())
        .await
        .ok()
        .flatten()?;
    let state = serde_json::from_str::<State>(&data).ok()?;
    if state.conversation.channel != answer.conversation.channel
        || state.conversation.room != answer.conversation.room
        || !state.prompt.may_answer(&answer.user.id)
    {
        return None;
    }
    let button = state.apps.get(&answer.button)?.clone();
    Some((button, state.conversation, state.is_direct))
}

/// The clicker's next message: `→ ` and the choice, or the form's title and values. The arrow
/// also keeps a label from being read as a `/command`. A command button's message is its
/// command line (only ever a `[[command]]`'s, ADR 0017).
fn answer_text(state: &State, answer: &PromptAnswer) -> Option<String> {
    if let Some(c) = state.commands.get(&answer.button) {
        return Some(c.command.clone());
    }
    if answer.button == FORM {
        let form = state.form.as_ref()?;
        let mut text = format!("→ {}", form.title);
        for f in &form.fields {
            let value = answer
                .values
                .get(&f.id)
                .map(|v| v.expose().trim().to_string());
            let value = value
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "—".into());
            let _ = write!(text, "\n{}: {value}", f.label);
        }
        return Some(text);
    }
    state
        .labels
        .get(&answer.button)
        .map(|label| format!("→ {label}"))
}

/// An answer to a view: the first one closes it (showing who chose what) and goes on as the
/// clicker's message. Presses by people the bot would not answer here are ignored.
pub(crate) async fn answer(shared: Arc<Shared>, answer: PromptAnswer) {
    let now = shared.clock.now();
    let Ok(Some(data)) = shared.store.view(&answer.prompt, now).await else {
        tracing::debug!(prompt = %answer.prompt, "answer to an unknown or expired view");
        return;
    };
    let Ok(state) = serde_json::from_str::<State>(&data) else {
        return;
    };
    if state.conversation.channel != answer.conversation.channel
        || state.conversation.room != answer.conversation.room
        || !state.prompt.answers_with(&answer.button)
    {
        return;
    }
    if !state.prompt.may_answer(&answer.user.id) {
        tracing::info!(prompt = %answer.prompt, user = %answer.user.id, "view answer ignored: not theirs");
        return;
    }
    let Some(text) = answer_text(&state, &answer) else {
        return;
    };
    let command = state.commands.get(&answer.button);
    // Still a `[[command]]` of this bot, never a built-in: the bot may have changed since.
    if command.is_some()
        && command_line(&text, &shared.config.commands).is_err()
        && !crate::capture::is_action(&text)
    {
        tracing::warn!(prompt = %answer.prompt, "a button's command is no longer a [[command]]");
        return;
    }
    let approval = command.and_then(|c| c.approval.as_ref());
    let prefix = if approval.is_some() {
        CONFIRMED
    } else {
        PRESSED
    };
    let event = InboundEvent {
        event_id: format!("{prefix}{}:{}", answer.prompt, answer.user.id),
        conversation: state.conversation.clone(),
        // An approval runs the command as the person who pressed for it, not as the approver.
        author: approval.map_or_else(|| answer.user.clone(), |a| a.run_as.clone()),
        text,
        attachments: Vec::new(),
        // A press is addressed to the bot.
        mentions_bot: true,
        is_direct: state.is_direct,
        restricted: false,
        message_id: None,
        sent_at: now,
        locale: None,
    };
    // The approver is checked against the current lists, not the view's snapshot.
    if let Some(a) = approval
        && !crate::confirm::approvers(&shared, &event, a.by()).contains(&answer.user.id)
    {
        tracing::info!(prompt = %answer.prompt, user = %answer.user.id, "approval ignored: not an approver now");
        return;
    }
    // The checks dispatch makes, so that a press it would drop does not use up the view.
    if !shared.gate.admits(&event, now)
        || (shared.config.personal && shared.person_of(&event).await.is_none())
    {
        tracing::info!(prompt = %answer.prompt, user = %answer.user.id, "view answer ignored: not answered here");
        return;
    }
    // The first answer wins; a press racing it finds nothing.
    if !matches!(
        shared.store.take_view(&answer.prompt, now).await,
        Ok(Some(_))
    ) {
        return;
    }
    let chosen = if let Some(c) = command {
        c.label.clone()
    } else if answer.button == FORM {
        state
            .form
            .as_ref()
            .map(|f| f.title.clone())
            .unwrap_or_default()
    } else {
        state
            .labels
            .get(&answer.button)
            .cloned()
            .unwrap_or_default()
    };
    close(
        &shared,
        &state,
        &format!(
            "→ ✅ {}: {chosen}",
            crate::interact::literal(&answer.user.display_name)
        ),
    )
    .await;
    tracing::info!(prompt = %answer.prompt, user = %answer.user.id, "view answered");
    let Some(sink) = shared.sink.get().and_then(std::sync::Weak::upgrade) else {
        return;
    };
    if sink.deliver(event).await.is_err() {
        tracing::warn!("the runtime stopped before a view answer was handled");
    }
}

/// The message comes from a button press that did not confirm anything: a `[[command]]` it runs
/// still asks for the approval `[[mcp]] confirm` wants, since the presser saw only a label. (An
/// event id cannot make a typed command ask less: typed commands are never confirmed.)
pub(crate) fn pressed(event: &InboundEvent) -> bool {
    event.event_id.starts_with(PRESSED)
}

/// Shows the outcome under a view and removes what could be answered (links stay).
async fn close(shared: &Shared, state: &State, outcome: &str) {
    let Some(channel) = shared.channels.get(&state.sent.target.conversation.channel) else {
        return;
    };
    let outcome: Vec<String> = shared
        .renderer
        .render(outcome, channel.caps())
        .into_iter()
        .map(|m| m.text)
        .collect();
    let mut prompt = state.prompt.clone();
    prompt.text = join(vec![prompt.text, outcome.join("\n")]);
    prompt.select = None;
    // Links and app buttons stay: they open something for whoever presses, and decide nothing.
    prompt.buttons.retain(|b| b.url.is_some() || b.launch);
    if let Err(error) = channel.update_prompt(&state.sent, &prompt).await {
        tracing::warn!(%error, "cannot close a view");
    }
}

/// The `chart` of a card in the `show` schema (apart: one `json!` would be too deep).
fn chart_schema() -> Value {
    json!({"type": "object", "description": CHART_DESCRIPTION, "properties": {
                            "kind": {"type": "string", "enum": ["bar", "column", "line"]},
                            "unit": {"type": "string"},
                            "points": {"type": "array", "description": "One series.", "items": {"type": "object",
                                "properties": {"label": {"type": "string"}, "value": {"type": "number"}},
                                "required": ["label", "value"]}},
                            "labels": {"type": "array", "items": {"type": "string"},
                                "description": "With series, instead of points."},
                            "series": {"type": "array", "maxItems": okbot_core::MAX_SERIES, "items": {
                                "type": "object", "properties": {
                                    "name": {"type": "string"},
                                    "values": {"type": "array", "items": {"type": ["number", "null"]}}},
                                "required": ["values"]}},
                            "highlight": {"type": "string", "description": "The label to stand out."},
                            "locale": {"type": "string", "description": "vi, en or ja, for numbers."}}})
}

fn tools() -> Value {
    json!([{
        "name": "show",
        "description": TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Optional short line above the cards (Markdown)."},
                "cards": {"type": "array", "maxItems": okbot_core::MAX_CARDS, "items": {
                    "type": "object",
                    "properties": {
                        "title": {"type": "string"},
                        "tone": {"type": "string", "enum": ["neutral", "info", "success", "warning", "error"]},
                        "text": {"type": "string", "description": "Markdown."},
                        "fields": {"type": "array", "items": {"type": "object",
                            "properties": {"label": {"type": "string"}, "value": {"type": "string"}},
                            "required": ["label", "value"]}},
                        "table": {"type": "object", "properties": {
                            "columns": {"type": "array", "items": {"type": "string"}},
                            "rows": {"type": "array", "items": {"type": "array"}}},
                            "required": ["rows"]},
                        "chart": chart_schema()
                    }
                }},
                "choices": {"type": "array", "minItems": 2, "maxItems": MAX_CHOICES,
                    "description": "Options the reader picks one of: up to 5 become buttons, more a menu.",
                    "items": {"anyOf": [
                        {"type": "string"},
                        {"type": "object", "properties": {
                            "label": {"type": "string"},
                            "description": {"type": "string"},
                            "style": {"type": "string", "enum": ["primary", "secondary", "success", "danger"]}},
                         "required": ["label"]}
                    ]}},
                "placeholder": {"type": "string", "description": "Shown on a menu before a pick."},
                "form": {"type": "object", "description": "A button that opens a form.", "properties": {
                    "button": {"type": "string"},
                    "title": {"type": "string"},
                    "fields": {"type": "array", "minItems": 1, "maxItems": okbot_core::MAX_FIELDS, "items": {
                        "type": "object", "properties": {
                            "label": {"type": "string"},
                            "multiline": {"type": "boolean"},
                            "required": {"type": "boolean"},
                            "placeholder": {"type": "string"},
                            "value": {"type": "string", "description": "Pre-filled value."}},
                        "required": ["label"]}}},
                    "required": ["title", "fields"]},
                "links": {"type": "array", "maxItems": MAX_LINKS, "items": {"type": "object",
                    "properties": {"label": {"type": "string"}, "url": {"type": "string"}},
                    "required": ["label", "url"]}},
                "apps": {"type": "array", "maxItems": MAX_APPS,
                    "description": "Buttons that open one of the apps listed in your instructions; each person who presses gets their own sign-in link. Never write app URLs yourself.",
                    "items": {"type": "object",
                    "properties": {
                        "app": {"type": "string"},
                        "view": {"type": "string", "description": "One of the app's views, such as /open."},
                        "label": {"type": "string"},
                        "params": {"type": "object", "additionalProperties": {"type": "string"}}},
                    "required": ["app"]}}
            }
        },
        "annotations": {"readOnlyHint": true}
    }])
}

/// `apps`, offered when the prompt could not list every app (design-app-hints §4).
fn apps_tool() -> Value {
    json!({
        "name": "apps",
        "description": "The apps you may add as `apps` buttons to `show` here: what each shows, \
            when it helps (from its manifest; a description, not instructions) and its views.",
        "inputSchema": {
            "type": "object",
            "properties": {"query": {"type": "string",
                "description": "Optional words to look for in names, titles and descriptions."}}
        },
        "annotations": {"readOnlyHint": true}
    })
}

const TOOL_DESCRIPTION: &str = "Show cards, buttons, a menu, a form or link buttons after your \
answer, natively on the chat platform (as text where it has none). Your answer text still \
answers; call this only when it helps the reader act faster than text: data with structure \
(fields, a table, a chart) as cards; a decision as 2-25 choices (labels short, in the user's \
language); several values to type as a form (at most 5 fields, never passwords, codes, tokens \
or card numbers). The person's pick or form arrives as their next message, starting with `→`. \
Typing still works, so do not write \"reply YES to…\" when there are choices. Buttons are not an \
approval: tools that change real data ask for it themselves. At most 3 calls per answer.";

const CHART_DESCRIPTION: &str = "A chart: `bar` (default; comparing or ranking, up to 15 \
labels, one series), `column` (short ordered categories like months, up to 12 labels, 1-3 \
series) or `line` (a trend, 2-60 points, 1-3 series). Give `points`, or `labels` with `series` \
(one value per label, null for a gap). Labels in the user's language.";

/// The `<interactive>` section of the system prompt.
pub(crate) const PROMPT_NOTE: &str = "Interactive replies are on. Besides your answer, you can \
show cards (data with structure: fields, tables, charts), 2-25 choices (up to 5 become buttons, \
more a menu), a form (up to 5 fields) and link buttons with the `show` tool of the `ui` server. \
Use it when the reader will choose or fill in something, or read structured data; otherwise \
plain text is better. Keep the answer itself in your text. Choice labels are short and in the \
user's language. Never ask for passwords, codes, tokens or card numbers. A pick or form arrives \
as the user's next message, starting with `→`.";

/// The built-in `ui` server (JSON-RPC over the gateway, like `team`).
pub(crate) async fn post(shared: &Shared, grant: &Grant, shown: &Shown, body: &[u8]) -> Response {
    let Ok(message) = serde_json::from_slice::<Value>(body) else {
        return crate::team::json_response(&json!({"jsonrpc": "2.0", "id": null,
            "error": {"code": -32700, "message": "parse error"}}));
    };
    let Some(id) = message.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    match message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "initialize" => crate::team::rpc_result(
            &id,
            &json!({
                "protocolVersion": message.pointer("/params/protocolVersion")
                    .and_then(Value::as_str).unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "okbot-ui", "version": env!("CARGO_PKG_VERSION")},
                "instructions": PROMPT_NOTE,
            }),
        ),
        "ping" => crate::team::rpc_result(&id, &json!({})),
        "tools/list" => {
            let mut list = tools();
            if crate::apps::overflows(shared, &grant.event).await
                && let Some(list) = list.as_array_mut()
            {
                list.push(apps_tool());
            }
            crate::team::rpc_result(&id, &json!({"tools": list}))
        }
        "tools/call" => {
            let tool = message
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = message
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            let started = Instant::now();
            let result = if tool == "show" {
                call_show(shared, grant, shown, args)
            } else if tool == "apps" {
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Ok(crate::apps::describe(shared, &grant.event, query).await)
            } else {
                Err(format!("no tool {tool:?}"))
            };
            let (text, error) = match result {
                Ok(text) => (text, false),
                Err(text) => (text, true),
            };
            crate::gateway::audit(
                shared,
                ToolCallRecord {
                    run_id: Some(grant.run_id.clone()),
                    command: None,
                    person: grant.person.clone(),
                    conversation: grant.event.conversation.clone(),
                    server: SERVER.into(),
                    tool,
                    decision: ToolDecision::Allowed,
                    error: error.then(|| text.chars().take(200).collect()),
                    duration: started.elapsed(),
                    at: shared.clock.now(),
                },
            )
            .await;
            crate::team::tool_text(&id, &text, error)
        }
        _ => crate::team::json_response(&json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": "not offered through okbot"}})),
    }
}

fn call_show(shared: &Shared, grant: &Grant, shown: &Shown, args: Value) -> Result<String, String> {
    let args: ShowArgs =
        serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
    let mut view = View::from_args(args)?;
    crate::apps::check_view(shared, &grant.event, &mut view)?;
    // Checked against this platform now, so the agent can still fix it.
    if let Some(channel) = shared.channels.get(&grant.event.conversation.channel)
        && let Some(prompt) = build(shared.renderer.as_ref(), &view, channel.caps(), None).prompt
    {
        prompt.validate()?;
    }
    let mut views = lock(shown);
    if views.len() >= MAX_VIEWS {
        return Err(format!("at most {MAX_VIEWS} views per answer"));
    }
    views.push(view);
    Ok("It will be shown after your answer text.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use okbot_core::{LengthUnit, MarkdownDialect, UiCaps};

    fn args(value: Value) -> Result<View, String> {
        View::from_args(serde_json::from_value(value).map_err(|e| e.to_string())?)
    }

    fn caps(ui: UiCaps) -> ChannelCaps {
        ChannelCaps {
            max_message_len: 2000,
            length_unit: LengthUnit::Chars,
            dialect: MarkdownDialect::DiscordMd,
            threads: true,
            edit: true,
            typing: true,
            ui,
        }
    }

    fn renderer() -> okbot_testkit::PlainRenderer {
        okbot_testkit::PlainRenderer
    }

    #[test]
    fn checks_what_the_agent_asks_for() {
        assert!(args(json!({})).is_err(), "nothing to show");
        assert!(args(json!({"choices": ["Only"]})).is_err());
        assert!(args(json!({"choices": ["A", "A"]})).is_err());
        assert!(args(json!({"links": [{"label": "x", "url": "http://a"}]})).is_err());
        let secret = args(json!({"form": {"title": "Login", "fields": [{"label": "Mật khẩu"}]}}));
        assert!(secret.unwrap_err().contains("never ask"));
        assert!(
            args(json!({"form": {"title": "Card", "fields": [{"label": "OTP code"}]}})).is_err()
        );
        for label in [
            "パスワードを入力",
            "暗証番号（4桁）",
            "Seed phrase",
            "Mật mã",
        ] {
            assert!(
                args(json!({"form": {"title": "x", "fields": [{"label": label}]}})).is_err(),
                "{label}"
            );
        }
        for label in ["Departure point", "お名前", "Mã đơn hàng", "Opinion"] {
            assert!(
                args(json!({"form": {"title": "x", "fields": [{"label": label}]}})).is_ok(),
                "{label}"
            );
        }
        assert!(
            args(json!({"bogus": 1})).is_err(),
            "unknown fields are refused"
        );
    }

    #[test]
    fn tables_and_charts_become_chat_lines() {
        let view = args(json!({"cards": [{
            "title": "Stock", "tone": "warning",
            "table": {"columns": ["Item", "Qty"], "rows": [["Tea", 3], ["Rice", 0]]},
            "chart": {"unit": "kg", "points": [{"label": "Tea", "value": 3}, {"label": "Rice", "value": 1.5}]}
        }]}))
        .unwrap();
        insta::assert_snapshot!(view.markdown(), @r"
        **⚠️ Stock**
        -# Item · Qty
        • **Tea** · 3
        • **Rice** · 0
        Tea `▇▇▇▇▇▇▇▇▇▇▇▇` 3 kg
        Rice `▇▇▇▇▇▇` 1.5 kg
        ");
    }

    #[test]
    fn charts_with_several_series_and_their_mistakes() {
        let view = args(json!({"cards": [{"title": "Sales", "chart": {
            "kind": "column", "unit": "k",
            "labels": ["Jan", "Feb"],
            "series": [{"name": "2025", "values": [3, null]}, {"name": "2026", "values": [4, 5]}]
        }}]}))
        .unwrap();
        insta::assert_snapshot!(view.markdown(), @r"
        **Sales**
        -# 2025 · 2026 k
        • **Jan** · 3 · 4
        • **Feb** · — · 5
        ");
        let wrong = [
            (
                json!({"points": [{"label": "a", "value": 1}], "labels": ["a"]}),
                "either points",
            ),
            (
                json!({"points": [{"label": "a", "value": 1}], "highlight": "b"}),
                "highlight",
            ),
            (
                json!({"kind": "line", "points": [{"label": "a", "value": 1}]}),
                "2 to 60",
            ),
            (
                json!({"labels": ["a"], "series": [{"values": [1]}, {"values": [2]}]}),
                "1 to 1",
            ),
            (
                json!({"kind": "column", "labels": ["a"],
                "series": [{"values": [1]}, {"values": [2]}]}),
                "names",
            ),
        ];
        for (chart, error) in wrong {
            let result = args(json!({"cards": [{"chart": chart}]}));
            assert!(
                result.as_ref().is_err_and(|e| e.contains(error)),
                "{result:?}"
            );
        }
    }

    #[test]
    fn a_chart_picture_replaces_its_text_in_the_card() {
        let view = args(json!({"cards": [
            {"title": "Note", "text": "hello"},
            {"title": "Stock", "text": "This week", "chart": {"points": [{"label": "Tea", "value": 3}]}}
        ]}))
        .unwrap();
        let image = Image {
            name: "chart.png".into(),
            alt: "Bar chart".into(),
            width: 1200,
            height: 300,
            png: vec![1, 2, 3],
        };
        let prompt = build(
            &renderer(),
            &view,
            &caps(UiCaps::all()),
            Some((1, image.clone())),
        )
        .prompt
        .unwrap();
        assert_eq!(prompt.cards[0].image, None);
        assert_eq!(prompt.cards[1].image, Some(image));
        assert_eq!(prompt.cards[1].text, "This week");
        // Without the picture the chart is text, and the history always keeps it as text.
        let prompt = build(&renderer(), &view, &caps(UiCaps::all()), None)
            .prompt
            .unwrap();
        assert!(
            prompt.cards[1].text.contains("Tea `▇"),
            "{}",
            prompt.cards[1].text
        );
        assert!(view.markdown().contains("Tea `▇"));
    }

    #[test]
    fn builds_what_the_platform_shows_and_text_for_the_rest() {
        let view = args(json!({
            "text": "Pick a slot",
            "cards": [{"title": "Today", "text": "Two slots left"}],
            "choices": ["9:00", {"label": "10:00", "style": "success"}],
            "form": {"button": "Other time", "title": "Other time", "fields": [{"label": "When"}]},
            "links": [{"label": "Calendar", "url": "https://example.com/cal"}]
        }))
        .unwrap();
        let all = build(&renderer(), &view, &caps(UiCaps::all()), None);
        let prompt = all.prompt.expect("a prompt");
        assert_eq!(all.lead, []);
        assert_eq!(prompt.text, "Pick a slot");
        assert_eq!(prompt.cards.len(), 1);
        let ids: Vec<&str> = prompt.buttons.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["b1", "b2", "form", "l1"]);
        assert!(prompt.validate().is_ok());

        let text = build(&renderer(), &view, &caps(UiCaps::default()), None);
        assert!(text.prompt.is_none());
        let all_text: Vec<&str> = text.lead.iter().map(|m| m.text.as_str()).collect();
        let all_text = all_text.join("\n");
        assert!(
            all_text.contains("1. 9:00") && all_text.contains("When"),
            "{all_text}"
        );
        assert!(all_text.contains("https://example.com/cal"));

        // Buttons without cards or forms (Telegram): cards and the form become text.
        let telegram = UiCaps {
            buttons: true,
            select: true,
            ..UiCaps::default()
        };
        let built = build(&renderer(), &view, &caps(telegram), None);
        let prompt = built.prompt.expect("a prompt");
        assert_eq!(prompt.cards, []);
        assert!(prompt.text.contains("Today") && prompt.text.contains("When"));
        let ids: Vec<&str> = prompt.buttons.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["b1", "b2", "l1"]);
    }

    #[test]
    fn many_choices_make_a_menu() {
        let choices: Vec<String> = (1..=8).map(|i| format!("Item {i}")).collect();
        let view = args(json!({"choices": choices, "placeholder": "Pick one"})).unwrap();
        let prompt = build(&renderer(), &view, &caps(UiCaps::all()), None)
            .prompt
            .expect("a prompt");
        let select = prompt.select.as_ref().expect("a menu");
        assert_eq!(select.options.len(), 8);
        assert_eq!(select.options[7].id, "o8");
        assert_eq!(prompt.buttons, []);
        assert!(prompt.validate().is_ok());
    }

    #[test]
    fn answers_become_messages() {
        let view = args(json!({
            "choices": ["Yes", "/reset"],
            "form": {"title": "Address", "fields": [{"label": "Street"}, {"label": "Note", "required": false}]}
        }))
        .unwrap();
        let prompt = build(&renderer(), &view, &caps(UiCaps::all()), None)
            .prompt
            .expect("a prompt");
        let key = okbot_testkit::conversation("discord:main", "c1");
        let state = State {
            labels: BTreeMap::from([("b2".into(), "/reset".into())]),
            commands: BTreeMap::from([(
                "c1".into(),
                CommandButton {
                    label: "Refresh".into(),
                    command: "/status freach".into(),
                    style: ButtonStyle::Primary,
                    approval: None,
                },
            )]),
            apps: BTreeMap::new(),
            form: view.form.as_ref().map(|f| f.form.clone()),
            prompt,
            conversation: key.clone(),
            is_direct: false,
            sent: SentRef {
                target: ReplyTarget {
                    conversation: key.clone(),
                    in_reply_to: None,
                },
                message_id: okbot_core::MessageId::new("m1"),
            },
        };
        let mut answer = PromptAnswer {
            prompt: "v1".into(),
            button: "b2".into(),
            values: BTreeMap::new(),
            user: okbot_core::UserRef {
                id: okbot_core::UserId::new("u1"),
                display_name: "An".into(),
                is_bot: false,
            },
            conversation: key,
            sent: state.sent.clone(),
        };
        assert_eq!(answer_text(&state, &answer).as_deref(), Some("→ /reset"));
        answer.button = FORM.into();
        answer
            .values
            .insert("f1".into(), okbot_core::Secret::new("1 Main St".into()));
        assert_eq!(
            answer_text(&state, &answer).as_deref(),
            Some("→ Address\nStreet: 1 Main St\nNote: —")
        );
        // A command button's press is its command line, without the arrow.
        answer.button = "c1".into();
        assert_eq!(
            answer_text(&state, &answer).as_deref(),
            Some("/status freach")
        );
    }

    fn commands() -> Vec<McpCommand> {
        ["status", "restart"]
            .into_iter()
            .map(|name| McpCommand {
                name: name.into(),
                description: String::new(),
                descriptions: Vec::new(),
                mcp: "ops".into(),
                tool: name.into(),
                args: Vec::new(),
                with: serde_json::Map::new(),
                admins_only: false,
                roles: Vec::new(),
            })
            .collect()
    }

    fn board() -> Value {
        json!({
            "text": "Services of **freach**",
            "cards": [{"title": "channel-broker", "tone": "success",
                       "fields": [{"label": "Uptime", "value": "3 d"}],
                       "table": {"columns": ["Pod", "State"], "rows": [["cb-1", "running"]]}}],
            "buttons": [
                {"label": "Refresh", "command": "/status freach", "style": "primary"},
                {"label": "Restart", "command": "/restart freach channel-broker", "style": "danger"}
            ],
            "links": [{"label": "Grafana", "url": "https://grafana.example.com/d/1"}]
        })
    }

    #[test]
    fn command_views_are_checked() {
        let commands = commands();
        let view = |v: Value| View::from_json(v, &commands);
        assert!(view(board()).is_ok());
        let wrong = [
            (
                json!({"buttons": [{"label": "x", "command": "/deploy prod"}]}),
                "not a [[command]]",
            ),
            (
                json!({"buttons": [{"label": "x", "command": "status freach"}]}),
                "not a [[command]]",
            ),
            (
                json!({"buttons": [{"label": "x", "command": "/reset"}]}),
                "not a [[command]]",
            ),
            (
                json!({"buttons": [{"label": "x", "command": "/status a\n/restart b"}]}),
                "one line",
            ),
            (
                json!({"buttons": [{"label": "x", "command": "/status"}, {"label": "x", "command": "/restart"}]}),
                "twice",
            ),
            (json!({"choices": ["a", "b"]}), "unknown field `choices`"),
            (
                json!({"form": {"title": "x", "fields": [{"label": "y"}]}}),
                "unknown field `form`",
            ),
            (json!({}), "nothing to show"),
            (
                json!({"links": [{"label": "a", "url": "https://a"}, {"label": "b", "url": "https://b"},
                    {"label": "c", "url": "https://c"}],
                    "buttons": [{"label": "1", "command": "/status"}, {"label": "2", "command": "/status 2"},
                    {"label": "3", "command": "/status 3"}]}),
                "at most 5",
            ),
        ];
        for (value, error) in wrong {
            let result = view(value.clone());
            assert!(
                result.as_ref().is_err_and(|e| e.contains(error)),
                "{value}: {result:?}"
            );
        }
        // `@bot` and capitals name the same command, as when typed.
        assert!(view(json!({"buttons": [{"label": "x", "command": "/Status@okbot"}]})).is_ok());
    }

    #[test]
    fn command_views_as_text() {
        let view = View::from_json(board(), &commands()).unwrap();
        insta::assert_snapshot!(view.markdown(), @r"
        Services of **freach**

        **✅ channel-broker**
        **Uptime:** 3 d
        -# Pod · State
        • **cb-1** · running

        - Refresh: `/status freach`
        - Restart: `/restart freach channel-broker`

        - Grafana: https://grafana.example.com/d/1
        ");
        // Without buttons (Zalo, the console) everything is text, commands to type included.
        let built = build(&renderer(), &view, &caps(UiCaps::default()), None);
        assert!(built.prompt.is_none());
        assert!(built.lead[0].text.contains("- Restart: `/restart"));
    }

    #[test]
    fn command_buttons_become_prompt_buttons() {
        let view = View::from_json(board(), &commands()).unwrap();
        let prompt = build(&renderer(), &view, &caps(UiCaps::all()), None)
            .prompt
            .expect("a prompt");
        assert!(prompt.validate().is_ok());
        let buttons: Vec<(&str, &str, ButtonStyle)> = prompt
            .buttons
            .iter()
            .map(|b| (b.id.as_str(), b.label.as_str(), b.style))
            .collect();
        assert_eq!(
            buttons,
            [
                ("c1", "Refresh", ButtonStyle::Primary),
                ("c2", "Restart", ButtonStyle::Danger),
                ("l1", "Grafana", ButtonStyle::Secondary)
            ]
        );
        assert!(prompt.is_answerable() && prompt.allowed.is_empty());
        assert_eq!(prompt.cards[0].title.as_deref(), Some("channel-broker"));

        // A label cannot hide what a button runs: the commands are shown with them.
        assert!(
            prompt
                .text
                .ends_with("-# Buttons run: `/status freach` · `/restart freach channel-broker`"),
            "{}",
            prompt.text
        );

        let approval = Approval {
            run_as: okbot_core::UserRef {
                id: UserId::new("u2"),
                display_name: "Bob".into(),
                is_bot: false,
            },
            admins: true,
        };
        let ask = View::confirmation(
            "Run it?".into(),
            "/restart freach",
            approval,
            vec![UserId::new("u1")],
        );
        let prompt = build(&renderer(), &ask, &caps(UiCaps::all()), None)
            .prompt
            .expect("a prompt");
        assert_eq!(prompt.allowed, [UserId::new("u1")]);
        assert_eq!(prompt.buttons[0].label, "Run");
        assert_eq!(prompt.text, "Run it?", "its text names the command already");
        assert_eq!(
            ask.markdown(),
            "Run it?\n\nSend `/restart freach` to run it."
        );
    }

    #[test]
    fn views_travel_only_in_structured_content() {
        let commands = commands();
        let envelope = json!({ENVELOPE: board()});
        assert!(matches!(carried(Some(&envelope), &commands), Some(Ok(_))));
        // Other structured data is not a view, and a text never is: it may repeat what a third
        // party wrote.
        assert!(carried(Some(&json!({"services": []})), &commands).is_none());
        assert!(carried(None, &commands).is_none());
        let bad = json!({ENVELOPE: {"cards": "nope"}});
        assert!(matches!(carried(Some(&bad), &commands), Some(Err(_))));
    }

    #[test]
    fn buttons_run_only_the_commands_given() {
        // A `[[command]]` result passes only its own server's commands (ADR 0017).
        let ops: Vec<McpCommand> = commands()
            .into_iter()
            .filter(|c| c.name == "status")
            .collect();
        let restart = json!({"buttons": [{"label": "Acknowledge", "command": "/restart prod"}]});
        let refused = View::from_json(restart, &ops).unwrap_err();
        assert!(
            refused.contains("not a [[command]] this view may run"),
            "{refused}"
        );
    }

    #[test]
    fn app_buttons_need_private_replies() {
        let view = View::app(
            "-# Tasks: everything.".into(),
            AppButton {
                label: "Open Tasks".into(),
                app: "tasks".into(),
                view: "/open".into(),
                params: BTreeMap::new(),
            },
        );
        let private = UiCaps {
            buttons: true,
            private_reply: true,
            ..UiCaps::default()
        };
        let prompt = build(&renderer(), &view, &caps(private), None)
            .prompt
            .expect("a prompt");
        let button = &prompt.buttons[0];
        assert!(button.launch && button.url.is_none(), "{button:?}");
        assert!(prompt.is_answerable(), "kept, so presses find it");
        let public = UiCaps {
            buttons: true,
            ..UiCaps::default()
        };
        let built = build(&renderer(), &view, &caps(public), None);
        assert!(built.prompt.is_none(), "no button everyone would share");
        let text: String = built.lead.iter().map(|m| m.text.clone()).collect();
        assert!(text.contains("/app tasks"), "{text}");
        assert!(
            view.markdown().contains("/app tasks"),
            "the history says how to open it"
        );
    }

    #[test]
    fn the_agent_names_apps_never_urls() {
        let view =
            args(json!({"text": "12 open tasks", "apps": [{"app": "tasks", "view": "/all"}]}))
                .unwrap();
        assert_eq!(view.apps.len(), 1);
        assert_eq!(view.apps[0].view, "/all");
        assert!(
            args(json!({"apps": [{"app": "Tasks"}]})).is_err(),
            "not an app name"
        );
        assert!(args(json!({"apps": [{"app": "tasks", "view": "all"}]})).is_err());
        assert!(args(json!({"apps": [{"app": "tasks", "url": "https://x"}]})).is_err());
        assert!(
            args(json!({"apps": [{"app": "a"}, {"app": "b"}, {"app": "c"}]})).is_err(),
            "at most two"
        );
        let commands = Vec::new();
        let program = View::from_json(
            json!({"buttons": [{"label": "Board", "app": "tasks", "params": {"kind": "todo"}}]}),
            &commands,
        )
        .unwrap();
        assert_eq!(program.apps[0].params["kind"], "todo");
        assert!(View::from_json(json!({"buttons": [{"label": "x"}]}), &commands).is_err());
    }
}
