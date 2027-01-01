use super::ChatMessage;

/// One message per turn: neighbours of the same role (a question that got no answer, then the
/// next one) become one. Strict chat templates refuse them otherwise.
pub fn merge_roles(history: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::with_capacity(history.len());
    for m in history {
        match out.last_mut() {
            Some(last) if last.role == m.role => {
                last.content.push_str("\n\n");
                last.content.push_str(&m.content);
            }
            _ => out.push(m),
        }
    }
    out
}

/// Without the answers at the start whose question was dropped.
pub fn from_user(history: Vec<ChatMessage>) -> Vec<ChatMessage> {
    history
        .into_iter()
        .skip_while(|m| m.role != "user")
        .collect()
}

/// Keep the newest messages whose total length fits `char_budget`; oldest are dropped first.
/// The last message (the current turn) is always kept.
pub fn budget(history: Vec<ChatMessage>, char_budget: usize) -> Vec<ChatMessage> {
    let mut used = 0usize;
    let mut keep = 0usize;
    for (i, m) in history.iter().rev().enumerate() {
        used += m.content.chars().count();
        if i > 0 && used > char_budget {
            break;
        }
        keep += 1;
    }
    let skip = history.len() - keep;
    history.into_iter().skip(skip).collect()
}
