//! Slash commands: what typing `/name arguments` in the composer does, as in Element.
//!
//! [`COMMANDS`] is the whole list; autocomplete, `/help`, permission checks and running a
//! command all read it.

use std::sync::Arc;

use ferrune_core::{
    AvatarSource, BodyText, Command, MessageBody, Moderation, RoomAction, RoomEdit, RoomSettingsRequest, SettingsRequest,
    escape_html, vm::Permissions,
};
use ferrune_l10n::{Msg, msg, tr};
use rune::{FileDialogOptions, Tx};
use ruma::UserId;

use crate::{
    app::State,
    ui::{
        composer::{self, ComposerDialog},
        room_settings,
    },
};

/// How `/help` groups the commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Messages,
    Actions,
    Admin,
    Advanced,
}

impl Category {
    pub const ALL: [(Category, Msg); 4] = [
        (Category::Messages, msg!(ctx: "command category", "Messages")),
        (Category::Actions, msg!(ctx: "command category", "Actions")),
        (Category::Admin, msg!(ctx: "command category", "Admin")),
        (Category::Advanced, msg!(ctx: "command category", "Advanced")),
    ];
}

pub struct SlashCommand {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// The arguments as `/help` shows them, if it takes any; optional ones are in square brackets.
    pub args: Option<Msg>,
    pub description: Msg,
    pub category: Category,
    /// Whether the room's power levels let the user run it.
    allowed: fn(&Permissions) -> bool,
    run: Run,
}

enum Run {
    /// Sends the message this makes of the arguments, or reports how to use the command.
    Message(fn(Args) -> Option<MessageBody>),
    Action(fn(&mut State, &str, &mut Tx) -> Result<(), Failure>),
}

/// What a command is given.
pub struct Args<'a> {
    /// The text after the command's name, trimmed, with mentions as user IDs.
    text: &'a str,
    /// The same as a message of its own, formatting and mentions included.
    body: MessageBody,
}

/// Why a command didn't run.
#[derive(Debug, PartialEq)]
pub enum Failure {
    /// The arguments don't fit; the command's usage says what does.
    Usage,
    Message(String),
}

type Action = Result<(), Failure>;

const fn anyone(_: &Permissions) -> bool {
    true
}

const fn command(
    name: &'static str,
    args: Option<Msg>,
    description: Msg,
    category: Category,
    allowed: fn(&Permissions) -> bool,
    run: Run,
) -> SlashCommand {
    SlashCommand { name, aliases: &[], args, description, category, allowed, run }
}

impl SlashCommand {
    const fn or(self, aliases: &'static [&'static str]) -> Self {
        Self { aliases, ..self }
    }

    pub fn matches(&self, name: &str) -> bool {
        self.name == name || self.aliases.contains(&name)
    }

    pub fn is_allowed(&self, perms: &Permissions) -> bool {
        (self.allowed)(perms)
    }

    pub fn usage(&self) -> String {
        match self.args {
            None => format!("/{}", self.name),
            Some(args) => format!("/{} {}", self.name, args.tr()),
        }
    }
}

pub static COMMANDS: &[SlashCommand] = &[
    command("me", Some(msg!("<message>")), msg!("Displays action"), Category::Messages, anyone, Run::Message(|args| (!args.text.is_empty()).then(|| args.body.emote()))),
    command("shrug", Some(msg!("[<message>]")), msg!("Prepends ¯\\_(ツ)_/¯ to a plain-text message"), Category::Messages, anyone, Run::Message(|args| prefixed("¯\\_(ツ)_/¯", args))),
    command("tableflip", Some(msg!("[<message>]")), msg!("Prepends (╯°□°）╯︵ ┻━┻ to a plain-text message"), Category::Messages, anyone, Run::Message(|args| prefixed("(╯°□°）╯︵ ┻━┻", args))),
    command("unflip", Some(msg!("[<message>]")), msg!("Prepends ┬──┬ ノ( ゜-゜ノ) to a plain-text message"), Category::Messages, anyone, Run::Message(|args| prefixed("┬──┬ ノ( ゜-゜ノ)", args))),
    command("lenny", Some(msg!("[<message>]")), msg!("Prepends ( ͡° ͜ʖ ͡°) to a plain-text message"), Category::Messages, anyone, Run::Message(|args| prefixed("( ͡° ͜ʖ ͡°)", args))),
    command("plain", Some(msg!("<message>")), msg!("Sends a message as plain text, without interpreting it as Markdown"), Category::Messages, anyone, Run::Message(|args| (!args.text.is_empty()).then(|| MessageBody::plain(args.text)))),
    command("html", Some(msg!("<message>")), msg!("Sends a message as HTML, without interpreting it as Markdown"), Category::Messages, anyone, Run::Message(|args| (!args.text.is_empty()).then(|| html(args.text.to_owned(), args.text)))),
    command("spoiler", Some(msg!("<message>")), msg!("Sends the given message as a spoiler"), Category::Messages, anyone, Run::Message(spoiler)),
    command("rainbow", Some(msg!("<message>")), msg!("Sends the given message coloured as a rainbow"), Category::Messages, anyone, Run::Message(rainbow)),
    command("rainbowme", Some(msg!("<message>")), msg!("Sends the given emote coloured as a rainbow"), Category::Messages, anyone, Run::Message(|args| rainbow(args).map(MessageBody::emote))),
    command("topic", Some(msg!("[<topic>]")), msg!("Gets or sets the room topic"), Category::Admin, anyone, Run::Action(topic)),
    command("roomname", Some(msg!("<name>")), msg!("Sets the room name"), Category::Admin, |p| p.edit_details, Run::Action(|s, args, _| {
        edit(s, RoomEdit::Name(required(args)?))
    })),
    command("nick", Some(msg!("<display_name>")), msg!("Changes your display name"), Category::Actions, anyone, Run::Action(|s, args, _| {
        s.send(Command::Settings(SettingsRequest::SetDisplayName(required(args)?)));
        Ok(())
    })),
    command("myroomnick", Some(msg!("<display_name>")), msg!("Changes your display name in the current room only"), Category::Actions, anyone, Run::Action(|s, args, _| {
        act(s, RoomAction::Nick(Some(required(args)?)))
    }))
    .or(&["roomnick"]),
    command("myroomavatar", Some(msg!("[<mxc_url>]")), msg!("Changes your profile picture in this current room only"), Category::Actions, anyone, Run::Action(|s, args, tx| match args {
        "" => {
            pick_image(tx, |s, path| s.send(Command::RoomAction(RoomAction::Avatar(AvatarSource::File(path)))));
            Ok(())
        }
        url => act(s, RoomAction::Avatar(AvatarSource::Uploaded(url.to_owned()))),
    })),
    command("myavatar", Some(msg!("[<mxc_url>]")), msg!("Changes your profile picture in all rooms"), Category::Actions, anyone, Run::Action(|s, args, tx| match args {
        "" => {
            pick_image(tx, |s, path| s.send(Command::Settings(SettingsRequest::SetAvatar(path))));
            Ok(())
        }
        url => act(s, RoomAction::AccountAvatar(url.to_owned())),
    })),
    command("invite", Some(msg!("<user-id> [<reason>]")), msg!("Invites user with given id to current room"), Category::Actions, |p| p.invite, Run::Action(|s, args, _| {
        let (user, reason) = user_and_rest(args)?;
        match reason {
            Some(reason) => act(s, RoomAction::Invite { user, reason }),
            None => {
                let room = open_room(s)?;
                s.send(Command::Invite { room, user });
                Ok(())
            }
        }
    })),
    command("join", Some(msg!("<room-address>")), msg!("Joins room with given address"), Category::Actions, anyone, Run::Action(|s, args, _| {
        let address = room_address(s, &required(args)?);
        s.send(Command::JoinByAddress { address, via: Box::new([]) });
        Ok(())
    }))
    .or(&["j", "goto"]),
    command("part", Some(msg!("[<room-address>]")), msg!("Leave room"), Category::Actions, anyone, Run::Action(leave)).or(&["leave"]),
    command("remove", Some(msg!("<user-id> [<reason>]")), msg!("Removes user with given id from this room"), Category::Admin, |p| p.kick, Run::Action(|s, args, _| moderate(s, args, Moderation::Kick)))
        .or(&["kick"]),
    command("ban", Some(msg!("<user-id> [<reason>]")), msg!("Bans user with given id"), Category::Admin, |p| p.ban, Run::Action(|s, args, _| moderate(s, args, Moderation::Ban))),
    command("unban", Some(msg!("<user-id>")), msg!("Unbans user with given ID"), Category::Admin, |p| p.ban, Run::Action(|s, args, _| moderate(s, args, Moderation::Unban))),
    command("ignore", Some(msg!("<user-id>")), msg!("Ignores a user, hiding their messages from you"), Category::Actions, anyone, Run::Action(|s, args, _| ignore(s, args, true))),
    command("unignore", Some(msg!("<user-id>")), msg!("Stops ignoring a user, showing their messages going forward"), Category::Actions, anyone, Run::Action(|s, args, _| ignore(s, args, false))),
    command("op", Some(msg!("<user-id> [<power-level>]")), msg!("Define the power level of a user"), Category::Admin, |p| p.roles, Run::Action(|s, args, _| {
        let (user, level) = user_and_rest(args)?;
        let level = level.map_or(Ok(50), |level| level.parse()).map_err(|_| Failure::Usage)?;
        edit(s, RoomEdit::Role { user, level: Some(level) })
    })),
    command("deop", Some(msg!("<user-id>")), msg!("Deops user with given id"), Category::Admin, |p| p.roles, Run::Action(|s, args, _| {
        let user = user(args)?;
        edit(s, RoomEdit::Role { user, level: None })
    })),
    command("msg", Some(msg!("<user-id> <message>")), msg!("Sends a message to the given user"), Category::Actions, anyone, Run::Action(|s, args, _| {
        let (user, body) = user_and_rest(args)?;
        act(s, RoomAction::Message { user, body: body.ok_or(Failure::Usage)? })
    })),
    command("query", Some(msg!("<user-id>")), msg!("Opens chat with the given user"), Category::Actions, anyone, Run::Action(|s, args, _| {
        let user = user(args)?;
        s.send(Command::StartDm(user));
        Ok(())
    })),
    command("converttodm", None, msg!("Converts the room to a DM"), Category::Actions, anyone, Run::Action(|s, args, _| {
        nothing(args)?;
        act(s, RoomAction::SetDirect(true))
    })),
    command("converttoroom", None, msg!("Converts the DM to a room"), Category::Actions, anyone, Run::Action(|s, args, _| {
        nothing(args)?;
        act(s, RoomAction::SetDirect(false))
    })),
    command("discardsession", None, msg!("Forces the current outbound group session in an encrypted room to be discarded"), Category::Advanced, anyone, Run::Action(|s, args, _| {
        nothing(args)?;
        let encrypted = s.session().and_then(|s| s.room.as_ref()?.details.as_ref()).is_some_and(|details| details.encrypted);
        if !encrypted {
            return Err(Failure::Message(tr!("This room isn't encrypted").into()));
        }
        act(s, RoomAction::DiscardSession)
    })),
    command("upgraderoom", Some(msg!("<new_version>")), msg!("Upgrades a room to a new version"), Category::Admin, |p| p.upgrade, Run::Action(|s, args, _| {
        let (version, room) = (required(args)?, open_room(s)?);
        room_settings::open_upgrade(s, room, version.into());
        Ok(())
    })),
    command("help", None, msg!("Displays list of commands with usages and descriptions"), Category::Advanced, anyone, Run::Action(|s, _, _| {
        composer::open_dialog(s, ComposerDialog::Help);
        Ok(())
    })),
];

pub fn find(name: &str) -> Option<&'static SlashCommand> {
    COMMANDS.iter().find(|command| command.matches(name))
}

/// Commands whose name starts with what was typed, those that contain it after them.
pub fn suggest(query: &str, perms: &Permissions) -> Vec<&'static SlashCommand> {
    let names = |command: &SlashCommand, test: fn(&str, &str) -> bool| test(command.name, query) || command.aliases.iter().any(|alias| test(alias, query));
    let allowed = || COMMANDS.iter().filter(|command| command.is_allowed(perms));
    let starts = allowed().filter(|command| names(command, |name, query| name.starts_with(query)));
    let contains = allowed().filter(|command| {
        !names(command, |name, query| name.starts_with(query)) && names(command, |name, query| name.contains(query))
    });
    starts.chain(contains).collect()
}

/// What typed text means to the composer.
#[derive(Debug, PartialEq)]
pub enum Input<'a> {
    Message,
    /// A message whose first slash is doubled to keep it from being a command.
    Escaped,
    Command {
        name: &'a str,
        /// Where the arguments start.
        args: usize,
    },
}

pub fn parse(text: &str) -> Input<'_> {
    let Some(rest) = text.strip_prefix('/') else { return Input::Message };
    if rest.starts_with('/') {
        return Input::Escaped;
    }
    let name = &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())];
    if name.is_empty() {
        return Input::Message;
    }
    let after = 1 + name.len();
    let args = text.len() - text[after..].trim_start().len();
    Input::Command { name, args }
}

/// What running a command came to.
pub enum Outcome {
    /// Send this message.
    Send(MessageBody),
    Done,
}

/// Runs `command` with the text after its name, in the open room.
pub fn run(s: &mut State, command: &SlashCommand, text: &str, body: MessageBody, tx: &mut Tx) -> Result<Outcome, String> {
    let perms = s.session().and_then(|s| s.room.as_ref()?.details.as_ref()).map(|details| details.perms).unwrap_or_default();
    if !command.is_allowed(&perms) {
        return Err(tr!("You don't have permission to use /{command} in this room", command = command.name));
    }
    let text = text.trim();
    let result = match command.run {
        Run::Message(message) => message(Args { text, body }).map(Outcome::Send).ok_or(Failure::Usage),
        Run::Action(action) => action(s, text, tx).map(|()| Outcome::Done),
    };
    result.map_err(|failure| match failure {
        Failure::Usage => tr!("Usage: {usage}", usage = command.usage()),
        Failure::Message(message) => message,
    })
}

fn prefixed(prefix: &str, args: Args) -> Option<MessageBody> {
    Some(MessageBody::plain(if args.text.is_empty() { prefix.to_owned() } else { format!("{prefix} {}", args.text) }))
}

fn html(html: String, plain: &str) -> MessageBody {
    MessageBody::new(BodyText::Html { html, plain: plain.to_owned() })
}

fn spoiler(args: Args) -> Option<MessageBody> {
    if args.text.is_empty() {
        return None;
    }
    let mut out = String::from("<span data-mx-spoiler>");
    escape_html(args.text, &mut out);
    out.push_str("</span>");
    Some(html(out, args.text))
}

fn rainbow(args: Args) -> Option<MessageBody> {
    if args.text.is_empty() {
        return None;
    }
    let count = args.text.chars().count() as f64;
    let mut out = String::new();
    for (i, c) in args.text.chars().enumerate() {
        if c.is_whitespace() {
            out.push(c);
            continue;
        }
        let rgb = rainbow_color(i as f64 / count);
        out.push_str(&format!("<span data-mx-color=\"#{rgb:06x}\">"));
        escape_html(c.encode_utf8(&mut [0; 4]), &mut out);
        out.push_str("</span>");
    }
    Some(html(out, args.text))
}

/// Element's rainbow: a turn around the CIELAB hue circle at one lightness, so that every
/// letter is as easy to read.
fn rainbow_color(turn: f64) -> u32 {
    let (sin, cos) = (turn * std::f64::consts::TAU).sin_cos();
    let (l, a, b) = (75.0, cos * 100.0, sin * 100.0);
    let y = (l + 16.0) / 116.0;
    let axis = |v: f64| if v > 6.0 / 29.0 { v.powi(3) } else { 3.0 * (6.0f64 / 29.0).powi(2) * (v - 4.0 / 29.0) };
    let (x, y, z) = (0.95047 * axis(y + a / 500.0), axis(y), 1.08883 * axis(y - b / 200.0));
    let channel = |linear: f64| {
        let linear = linear.clamp(0.0, 1.0);
        let v = if linear <= 0.0031308 { 12.92 * linear } else { 1.055 * linear.powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round() as u32
    };
    channel(3.24096994 * x - 1.53738318 * y - 0.49861076 * z) << 16
        | channel(-0.96924364 * x + 1.8759675 * y + 0.04155506 * z) << 8
        | channel(0.05563008 * x - 0.20397696 * y + 1.05697151 * z)
}

fn act(s: &State, action: RoomAction) -> Action {
    s.send(Command::RoomAction(action));
    Ok(())
}

/// Changes the open room as its settings do.
fn edit(s: &State, edit: RoomEdit) -> Action {
    let room = open_room(s)?;
    s.send(Command::RoomSettings(RoomSettingsRequest::Edit { room, edit }));
    Ok(())
}

fn open_room(s: &State) -> Result<Arc<str>, Failure> {
    s.session().and_then(|s| s.room.as_ref()).map(|room| room.id.clone()).ok_or_else(|| Failure::Message(tr!("No room is open").into()))
}

fn required(args: &str) -> Result<String, Failure> {
    if args.is_empty() { Err(Failure::Usage) } else { Ok(args.to_owned()) }
}

fn nothing(args: &str) -> Action {
    if args.is_empty() { Ok(()) } else { Err(Failure::Usage) }
}

fn user(args: &str) -> Result<Arc<str>, Failure> {
    match user_and_rest(args)? {
        (user, None) => Ok(user),
        _ => Err(Failure::Usage),
    }
}

/// A user ID, and what follows it.
fn user_and_rest(args: &str) -> Result<(Arc<str>, Option<String>), Failure> {
    let (user, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    if user.is_empty() {
        return Err(Failure::Usage);
    }
    if <&UserId>::try_from(user).is_err() {
        return Err(Failure::Message(tr!("{user} isn't a user ID like @alice:example.org", user)));
    }
    Ok((user.into(), Some(rest.trim().to_owned()).filter(|rest| !rest.is_empty())))
}

fn moderate(s: &State, args: &str, action: Moderation) -> Action {
    let (user, reason) = user_and_rest(args)?;
    s.send(Command::Moderate { user, action, reason });
    Ok(())
}

fn ignore(s: &mut State, args: &str, ignore: bool) -> Action {
    let user = user(args)?;
    if s.session().is_some_and(|session| session.account.user_id == user) {
        return Err(Failure::Message(tr!("You can't ignore yourself").into()));
    }
    s.send(Command::IgnoreUser { user, ignore });
    Ok(())
}

/// `address` with our own server's name added to a bare alias.
fn room_address(s: &State, address: &str) -> String {
    let own = s.session().and_then(|s| s.account.user_id.split_once(':')).map(|(_, server)| server);
    match own {
        Some(server) if address.starts_with('#') && !address.contains(':') => format!("{address}:{server}"),
        _ => address.to_owned(),
    }
}

fn leave(s: &mut State, args: &str, _: &mut Tx) -> Action {
    let room = open_room(s)?;
    let address = room_address(s, args);
    let alias = s.session().and_then(|s| s.room.as_ref()?.details.as_ref()?.alias.clone());
    if address.is_empty() || *address == *room || alias.is_some_and(|alias| *alias == *address) {
        room_settings::leave_now(s, room);
        return Ok(());
    }
    act(s, RoomAction::Leave(address))
}

fn topic(s: &mut State, args: &str, _: &mut Tx) -> Action {
    let details = s.session().and_then(|s| s.room.as_ref()?.details.as_ref());
    if args.is_empty() {
        let topic = details.and_then(|details| details.topic.clone()).filter(|topic| !topic.is_empty());
        composer::open_dialog(s, ComposerDialog::Topic(topic));
        return Ok(());
    }
    if !details.is_some_and(|details| details.perms.edit_details) {
        return Err(Failure::Message(tr!("You don't have permission to change the topic of this room").into()));
    }
    edit(s, RoomEdit::Topic(args.to_owned()))
}

fn pick_image(tx: &mut Tx, picked: fn(&State, std::path::PathBuf)) {
    let options = FileDialogOptions { title: tr!("Choose a profile picture").into(), ..FileDialogOptions::default() }
        .filter(tr!("Images"), &["png", "jpg", "jpeg", "gif", "webp"]);
    tx.open_file(options, move |s: &mut State, answer, _: &mut Tx| match answer {
        Ok(Some(path)) => picked(s, path),
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {err}", err), true),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(name: &str, text: &str) -> Option<MessageBody> {
        match find(name).expect("a command").run {
            Run::Message(message) => message(Args { text, body: text.into() }),
            Run::Action(_) => panic!("/{name} doesn't send a message"),
        }
    }

    #[test]
    fn input_is_parsed_as_element_does() {
        assert_eq!(parse("hello /me"), Input::Message);
        assert_eq!(parse("//me waves"), Input::Escaped);
        assert_eq!(parse("/ not a command"), Input::Message);
        assert_eq!(parse("/me  waves\nand smiles"), Input::Command { name: "me", args: 5 });
        assert_eq!(parse("/shrug"), Input::Command { name: "shrug", args: 6 });
        assert_eq!(parse("/me\nwaves"), Input::Command { name: "me", args: 4 });
        // A path is an unknown command, which the composer asks about.
        assert!(matches!(parse("/usr/bin is on the path"), Input::Command { name: "usr/bin", .. }));
        assert!(find("usr/bin").is_none());
    }

    #[test]
    fn names_and_aliases_are_unique() {
        let mut names: Vec<&str> = COMMANDS.iter().flat_map(|command| command.aliases.iter().copied().chain([command.name])).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        assert_eq!(find("kick").map(|command| command.name), Some("remove"));
        assert_eq!(find("leave").map(|command| command.name), Some("part"));
    }

    #[test]
    fn suggestions_respect_permissions_and_prefer_prefixes() {
        let names = |query: &str, perms: &Permissions| suggest(query, perms).into_iter().map(|command| command.name).collect::<Vec<_>>();
        let none = Permissions::default();
        assert!(!names("", &none).contains(&"ban"));
        assert_eq!(names("ba", &Permissions { ban: true, ..none }), ["ban", "unban"]);
        assert_eq!(names("room", &none), ["myroomnick", "myroomavatar", "converttoroom"]);
    }

    #[test]
    fn message_commands_make_their_messages() {
        assert_eq!(message("shrug", "who knows"), Some(MessageBody::plain("¯\\_(ツ)_/¯ who knows")));
        assert_eq!(message("tableflip", ""), Some(MessageBody::plain("(╯°□°）╯︵ ┻━┻")));
        assert_eq!(message("plain", "**as is**"), Some(MessageBody::plain("**as is**")));
        assert_eq!(message("me", "**waves**"), Some(MessageBody::from("**waves**").emote()));
        assert_eq!(message("me", ""), None);
        assert_eq!(
            message("spoiler", "a < b").map(|body| body.text),
            Some(BodyText::Html { html: "<span data-mx-spoiler>a &lt; b</span>".into(), plain: "a < b".into() })
        );
    }

    #[test]
    fn rainbow_colours_every_letter() {
        let body = message("rainbowme", "hi yo").expect("a message");
        assert!(body.emote);
        let BodyText::Html { html, plain } = body.text else { panic!("not HTML") };
        assert_eq!(plain, "hi yo");
        assert_eq!(html.matches("<span data-mx-color=\"#").count(), 4, "{html}");
        // It starts at red, as Element's does.
        assert!(html.starts_with("<span data-mx-color=\"#ff"), "{html}");
        let mut colors: Vec<&str> = html.split("color=\"").skip(1).map(|rest| &rest[..7]).collect();
        colors.dedup();
        assert_eq!(colors.len(), 4);
    }

    #[test]
    fn user_arguments_are_checked() {
        assert_eq!(user_and_rest("@bob:example.org  being  rude ").unwrap(), ("@bob:example.org".into(), Some("being  rude".into())));
        assert_eq!(user_and_rest("@bob:example.org").unwrap().1, None);
        assert_eq!(user_and_rest(""), Err(Failure::Usage));
        assert!(matches!(user_and_rest("bob"), Err(Failure::Message(message)) if message.contains("bob")));
        assert_eq!(user("@bob:example.org extra"), Err(Failure::Usage));
    }
}
