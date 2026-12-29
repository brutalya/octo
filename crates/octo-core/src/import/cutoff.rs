//! A stopped turn of an imported thread: the CLI's session has its finished steps, Octo the
//! reply as streamed, cut-off end included.
use crate::storage::{Message, Role, SourceMessage};

/// The session's messages plus what only Octo has of its last turn, `stored` being the
/// thread's messages before the refresh. None: the session has all of it.
pub fn with_partial(source: &[SourceMessage], stored: &[Message]) -> Option<Vec<SourceMessage>> {
    let [.., prompt, partial] = stored else {
        return None;
    };
    if prompt.role != Role::User || partial.role != Role::Assistant {
        return None;
    }
    // some sessions keep whole seconds only
    let since = prompt.created_at / 1000 * 1000;
    let turn = source.iter().filter(|m| m.created_at >= since);
    let mut out = source.to_vec();
    let mut rest = partial.content.trim();
    if turn.clone().any(|m| m.role == Role::User) {
        let steps = turn.filter(|m| m.role == Role::Assistant);
        for step in steps.flat_map(|m| m.content.split("\n\n")) {
            if let Some(r) = rest.strip_prefix(step.trim()) {
                rest = r.trim_start();
            }
        }
    } else {
        // stopped before the CLI wrote the prompt
        append(&mut out, prompt, &prompt.content);
    }
    if rest.is_empty() {
        return None;
    }
    append(&mut out, partial, rest);
    Some(out)
}

/// Messages are listed by time: never earlier than the one before.
fn append(out: &mut Vec<SourceMessage>, m: &Message, content: &str) {
    let last = out.last().map_or(0, |l| l.created_at);
    out.push(SourceMessage {
        role: m.role,
        content: content.to_string(),
        created_at: m.created_at.max(last),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: i64 = 1_767_000_000_500;

    fn src(role: Role, content: &str, created_at: i64) -> SourceMessage {
        SourceMessage {
            role,
            content: content.into(),
            created_at,
        }
    }

    fn stored(list: &[(Role, &str)]) -> Vec<Message> {
        list.iter()
            .map(|(role, content)| Message {
                id: String::new(),
                thread_id: String::new(),
                role: *role,
                content: content.to_string(),
                attachments: vec![],
                created_at: AT,
            })
            .collect()
    }

    fn merged(source: &[SourceMessage], own: &[(Role, &str)]) -> Option<Vec<String>> {
        with_partial(source, &stored(own))
            .map(|l| l.into_iter().map(|m| m.content).collect::<Vec<_>>())
    }

    #[test]
    fn only_the_cut_off_end_is_added() {
        let source = [
            src(Role::User, "elsewhere", AT - 60_000),
            src(Role::Assistant, "Half", AT - 50_000),
            src(Role::User, "go", AT + 20),
            src(Role::Assistant, "One.\n\nTwo.\n\n> Tool: Bash ls", AT + 40),
        ];
        assert_eq!(
            merged(
                &source,
                &[
                    (Role::User, "go"),
                    (Role::Assistant, "One.\n\nTwo.Half a rep")
                ]
            )
            .unwrap()[2..],
            ["go", "One.\n\nTwo.\n\n> Tool: Bash ls", "Half a rep"]
        );
    }

    #[test]
    fn nothing_is_added_when_the_session_has_it_all() {
        let source = [
            src(Role::User, "go", AT / 1000 * 1000),
            src(Role::Assistant, "One.\n\n> Tool: Bash ls", AT + 40),
        ];
        let own = [(Role::User, "go"), (Role::Assistant, "One.")];
        assert_eq!(merged(&source, &own), None);
        assert_eq!(merged(&source, &own[..1]), None);
        assert_eq!(merged(&source, &[]), None);
    }

    #[test]
    fn a_prompt_the_session_never_got_is_added_too() {
        let source = [src(Role::User, "elsewhere", AT - 60_000)];
        assert_eq!(
            merged(&source, &[(Role::User, "go"), (Role::Assistant, "Half")]).unwrap(),
            ["elsewhere", "go", "Half"]
        );
    }
}
