use crate::{
    model::{Action, Admin, Arm},
    store::Store,
};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

const TOPICS: [&str; 10] = [
    "billing",
    "search",
    "storage",
    "login",
    "metrics",
    "network",
    "rendering",
    "scheduler",
    "checkout",
    "indexer",
];
const ALIASES: [&str; 10] = [
    "invoices", "queries", "disks", "sessions", "gauges", "sockets", "layout", "jobs", "carts",
    "crawl",
];
struct Work {
    author: usize,
    primary: usize,
    secondary: Option<usize>,
    mention: Option<usize>,
    reply: Option<usize>,
    body: String,
}
impl Work {
    fn useful(&self, a: usize) -> bool {
        self.primary == a % 10
            || self.secondary == Some(a % 10)
            || self.mention == Some(a)
            || self.reply == Some(a)
    }
}
fn workload(n: usize, posts: usize) -> Vec<Work> {
    let mut seed = 42u64;
    let mut pick = |size: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 32) as usize % size
    };
    let mut previous = 0;
    (0..posts).map(|k|{
        let author=pick(n);
        let primary=pick(10);
        let secondary=(k%5==0).then(|| (primary+1+pick(9))%10);
        let mention=(k%7==0).then(||(author+1+pick(n-1))%n);
        let reply=(k>0 && k%11==0).then_some(previous);
        previous=author;
        let topic=if k%8==0{ALIASES[primary]}else{TOPICS[primary]};
        let mut body=format!("Change {k}: {topic} regression. Reproduced under load, please review the retry policy.");
        if let Some(t)=secondary{body.push_str(&format!(" Also affects {}.",TOPICS[t]));}
        if let Some(a)=mention{body.push_str(&format!(" @agent{a}"));}
        Work{author,primary,secondary,mention,reply,body}
    }).collect()
}
pub fn run(sizes: &[usize], posts: usize, mock: std::net::SocketAddr) -> Result<()> {
    ensure!(
        posts > 0 && sizes.iter().all(|n| *n >= 2),
        "need at least two agents and one post"
    );
    for &n in sizes {
        let work = workload(n, posts);
        for arm in [Arm::A, Arm::B, Arm::C] {
            let mut s = Store::open(Path::new(":memory:"))?;
            s.configure(
                Some(std::sync::Arc::new(crate::provider::Engine::mock(
                    mock,
                    crate::provider::DEFAULT_EMBED,
                    100000,
                )?)),
                &[],
            )?;
            s.admin(Admin::Project { name: "sim".into() })?;
            s.admin(Admin::Board {
                project: 1,
                name: "work".into(),
                arm,
            })?;
            for a in 0..n {
                let topic = TOPICS[a % 10];
                s.admin(Admin::Agent {
                    board: 1,
                    name: format!("agent{a}"),
                    role: format!("{topic} engineer"),
                })?;
                s.action(
                    a as i64 + 1,
                    Action::Context {
                        role: None,
                        task: Some(format!("Maintain {topic}")),
                        files: Some(format!("src/{topic}/mod.rs")),
                        actions: Some(format!("Patched {topic}")),
                        phase: None,
                    },
                )?;
            }
            let relevant: usize = work
                .iter()
                .map(|w| (0..n).filter(|&a| a != w.author && w.useful(a)).count())
                .sum();
            let (mut kept, mut useful, mut top, mut hits, mut tokens) =
                (0usize, 0usize, 0usize, 0usize, 0usize);
            let mut scoring = Duration::ZERO;
            let start = Instant::now();
            for (wave, chunk) in work.chunks(12).enumerate() {
                for (j, w) in chunk.iter().enumerate() {
                    let body = w.body.clone();
                    let action = if w.reply.is_some() {
                        Action::Reply {
                            parent: (wave * 12 + j) as i64,
                            body,
                        }
                    } else {
                        Action::Post { body }
                    };
                    s.action(w.author as i64 + 1, action)?;
                }
                let timer = Instant::now();
                while s.step()? {}
                scoring += timer.elapsed();
                for a in 0..n {
                    let data = s.action(
                        a as i64 + 1,
                        Action::Feed {
                            limit: 12,
                            peek: false,
                        },
                    )?;
                    ensure!(data["unread"] == 0, "wave did not drain");
                    for (pos, item) in data["items"].as_array().unwrap().iter().enumerate() {
                        let w = &work[item["id"].as_u64().unwrap() as usize - 1];
                        ensure!(w.author != a, "self discovery");
                        let hit = usize::from(w.useful(a));
                        kept += 1;
                        useful += hit;
                        tokens += w.body.len().div_ceil(4);
                        if pos < 4 {
                            top += 1;
                            hits += hit;
                        }
                    }
                }
            }
            let elapsed = start.elapsed().as_secs_f64();
            let pairs = posts * (n - 1);
            let fraction = |x: usize, y: usize| (y > 0).then(|| x as f64 / y as f64);
            println!(
                "{}",
                json!({"inference":"loopback mock","arm":arm,"agents":n,"posts":posts,"pairs":pairs,"kept":kept,"retention":fraction(kept,pairs),"useful_pairs":relevant,"useful_delivered":useful,"recall":fraction(useful,relevant),"first_four":top,"useful_first_four":hits,"simulated_precision_at_four":fraction(hits,top),"estimated_body_tokens":tokens,"measured_model_tokens":null,"cache_tokens":null,"task_success":null,"wall_seconds":elapsed,"score_seconds":scoring.as_secs_f64(),"score_pairs_per_second":pairs as f64/scoring.as_secs_f64(),"posts_per_second":posts as f64/elapsed})
            );
        }
    }
    Ok(())
}
