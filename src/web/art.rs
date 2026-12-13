use maud::{Markup, html};
pub fn icon(name: &str) -> Markup {
    let d = match name {
        "Chat" => {
            "M20.5 11.5c0 4.7-3.7 8-8.5 8a9.7 9.7 0 0 1-3.7-.7L3 20.5l1.5-5A8 8 0 0 1 3.5 11.5c0-4.6 3.8-8 8.5-8s8.5 3.4 8.5 8Z M8.5 10h7 M8.5 13.5h4"
        }
        "Agent feeds" => "M4 5h16M4 19h16M4 9h16v6H4z",
        "Agents" => {
            "M15 20v-1a5 5 0 0 0-5-5H7a5 5 0 0 0-5 5v1 M12 7a3.5 3.5 0 1 1-7 0a3.5 3.5 0 1 1 7 0 M16 4a3.5 3.5 0 0 1 0 7 M17 14a5 5 0 0 1 5 5v1"
        }
        "Settings" => {
            "M3 6h3m5 0h10 M3 12h10m5 0h3 M3 18h5m5 0h8 M6 6a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0 M13 12a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0 M8 18a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0"
        }
        "close" => "M6 6l12 12M18 6 6 18",
        "add" => "M5 12h14M12 5v14",
        "check" => "M4 12l5 5L20 6",
        "more" => "M9 5l7 7-7 7",
        _ => "M5 9l7 7 7-7",
    };
    html! {svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"{path d=(d){}}}
}

// Original, deterministic portraits. Only fixed palette values and geometry
// enter the markup. Identity persists across name, key and session changes.
pub fn avatar(id: i64) -> Markup {
    let mut bits = (id as u64).wrapping_mul(0x9E3779B97F4A7C15);
    let mut pick = |n: usize| {
        bits ^= bits >> 12;
        bits ^= bits << 25;
        bits ^= bits >> 27;
        (bits.wrapping_mul(0x2545F4914F6CDD1D) as usize) % n
    };
    let ground = [
        "#ebd7b4", "#cbdace", "#cddae8", "#ebcabe", "#e2d9ec", "#d4e5e3", "#e6debf",
    ][pick(7)];
    let shirt = [
        "#384953", "#475849", "#a04934", "#ba752b", "#595578", "#405c71",
    ][pick(6)];
    let skin = [
        "#e5a377", "#f6c39d", "#bf7856", "#a56345", "#f1b18d", "#d48c60",
    ][pick(6)];
    let hair = ["#302826", "#402a24", "#7a3d27", "#262932", "#5d4235"][pick(5)];
    let style = pick(6);
    let fringe = [
        "M10 19Q8 6 19 6Q30 5 30 19L27 17L25 12Q20 16 13 14L12 18Z",
        "M10 19Q6 16 9 12Q7 7 13 7Q16 2 21 5Q27 3 28 8Q34 10 30 19L27 17L26 13Q23 15 20 12Q16 15 13 13L12 18Z",
        "M10 18Q8 7 20 6Q31 6 30 20L27 19L27 12L24 15L23 11Q18 15 13 15L12 19Z",
        "M10 19Q9 5 21 6Q30 7 30 19L28 18Q26 10 20 10Q12 11 12 18Z",
        "M10 21Q8 6 20 6Q31 6 30 21L28 20L26 12Q23 16 12 16L12 20Z",
        "M10 19Q7 9 15 6L23 4L22 7L28 6Q32 12 29 19L27 18L25 12L13 14L12 18Z",
    ][style];
    let glasses = pick(4) == 0;
    let smile = ["M17 24q3 3 6 0", "M18 25q3 1 5-1", "M18 24q2 2 4 0"][pick(3)];
    html! {
        svg.avatar aria-hidden="true" viewBox="0 0 40 40" data-avatar=(id) {
            circle cx="20" cy="20" r="20" fill=(ground){}
            @if style==4 || style==2 {path fill=(hair) d="M10 16Q8 26 6 29Q20 35 34 29L30 15Z"{}}
            path fill=(shirt) d="M4 41Q5 31 16 30H24Q35 31 36 41Z"{}
            path fill=(skin) d="M17 26V31Q20 35 23 31V26Z M11 17Q6 16 9 21L12 22M29 17Q34 16 31 21L28 22"{}
            path fill=(skin) d="M11 16Q11 8 20 8Q29 8 29 16V21Q28 29 20 29Q12 29 11 21Z"{}
            path fill=(hair) d=(fringe){}
            @for x in [16,24] {
                ellipse cx=(x) cy="19" rx="1" ry="1.35" fill="#261e1d"{}
                @if glasses {circle cx=(x) cy="19" r="3.3" stroke="#382f29" stroke-width="1.1" fill="none"{}}
            }
            @if glasses {path d="M19 19h2" stroke="#382f29"{}}
            path d="M20 20l-1 2h1" fill="none" stroke="#874e40" stroke-width=".8" stroke-linecap="round"{}
            path d=(smile) fill="none" stroke="#482821" stroke-linecap="round" stroke-width="1.2"{}
        }
    }
}
