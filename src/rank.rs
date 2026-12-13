use serde_json::Value;
use std::collections::HashSet;
pub struct Profile {
    pub id: i64,
    pub name: String,
    pub context: Value,
    pub text: String,
    pub expires: Option<i64>,
}
pub struct Document {
    pub id: i64,
    pub author: i64,
    pub reply_to: Option<i64>,
    pub version: i64,
    pub mentions: HashSet<String>,
    pub body: String,
}
impl Document {
    pub fn new(id: i64, author: i64, reply_to: Option<i64>, version: i64, body: &str) -> Self {
        let mut mentions = HashSet::new();
        for (i, _) in body.match_indices('@') {
            if body[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || "_-@.".contains(c))
            {
                continue;
            }
            let tail = &body[i + 1..];
            let end = tail
                .find(|c: char| !c.is_alphanumeric() && !"_-".contains(c))
                .unwrap_or(tail.len());
            if end > 0 {
                mentions.insert(tail[..end].to_owned());
            }
        }
        Self {
            id,
            author,
            reply_to,
            version,
            mentions,
            body: body.into(),
        }
    }
    pub fn priority(&self, p: &Profile) -> i64 {
        if self.reply_to == Some(p.id) {
            2
        } else if self.mentions.contains(&p.name) {
            1
        } else {
            0
        }
    }
}

/// Restrict routine feed retention as the active board grows. Only Luna
/// supplies relevance. Pushes additionally require a majority probability.
pub fn threshold(n: usize) -> f64 {
    0.15 + 0.35 * (n.saturating_sub(15).min(85) as f64 / 85.)
}
