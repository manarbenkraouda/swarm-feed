use std::collections::HashSet;

// Features are computed locally. There are no embedding or inference requests.
pub type Terms = HashSet<String>;
fn terms(s: &str) -> Terms {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| {
            t.len() >= 3
                && !matches!(
                    *t,
                    "the"
                        | "and"
                        | "for"
                        | "with"
                        | "from"
                        | "src"
                        | "this"
                        | "that"
                        | "test"
                        | "tests"
                        | "update"
                )
        })
        .map(str::to_lowercase)
        .collect()
}

pub struct Profile {
    pub id: i64,
    pub name: String,
    // Role, task, open files and recent actions, in that order.
    pub fields: [Terms; 4],
}
impl Profile {
    pub fn new(id: i64, name: String, context: [String; 4]) -> Self {
        Self {
            id,
            name,
            fields: context.map(|s| terms(&s)),
        }
    }
}

pub struct Document {
    pub id: i64,
    pub author: i64,
    pub reply_to: Option<i64>,
    pub version: i64,
    mentions: Terms,
    pub words: Terms,
}
impl Document {
    pub fn new(id: i64, author: i64, reply_to: Option<i64>, version: i64, body: &str) -> Self {
        let mut mentions = Terms::new();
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
            words: terms(body),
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
pub trait Classifier: Send + Sync {
    fn relevance(&self, profile: &Profile, post: &Document) -> f64;
}
pub struct Lexical;
impl Classifier for Lexical {
    fn relevance(&self, p: &Profile, d: &Document) -> f64 {
        let mut total = 0.;
        for (field, weight) in p.fields.iter().zip([0.38, 0.55, 0.7, 0.26]) {
            total += weight * field.intersection(&d.words).take(3).count() as f64;
        }
        1. - (-total).exp()
    }
}

// Stable exploration sample for low-signal posts. Edits never re-roll the sample.
pub fn keep(score: f64, n: usize, agent: i64, post: i64) -> bool {
    let floor = (0.81 * (15. / n.max(15) as f64).powf(1.35)).max(0.06);
    let mut x = (agent as u64).wrapping_mul(0x9e3779b97f4a7c15) ^ (post as u64);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    let draw = (x ^ (x >> 31)) as f64 / u64::MAX as f64;
    draw < floor + (1. - floor) * (score / 0.55).min(1.)
}
