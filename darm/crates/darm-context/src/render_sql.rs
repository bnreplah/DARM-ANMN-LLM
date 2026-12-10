//! SQL text rendering of a [`QueryProfile`] for AUDIT DISPLAY ONLY.
//! The text is never executed anywhere in this crate (there is no SQL engine).

use crate::profile::{Intent, Order, QueryProfile};
use std::fmt::Write as _;

const MAX_LITERAL_CHARS: usize = 200;
const MAX_ITEMS: usize = 64;

/// One escaped string literal: `'` doubled, `\` doubled, control characters
/// as `\xNN`, capped at 200 characters.
pub fn literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_LITERAL_CHARS).saturating_add(2));
    out.push('\'');
    for c in s.chars().take(MAX_LITERAL_CHARS) {
        match c {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", u32::from(c) & 0xff);
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().take(MAX_ITEMS).map(|s| literal(s)).collect();
    format!("({})", parts.join(", "))
}

pub(crate) fn render(p: &QueryProfile) -> String {
    let mut sql = String::from("SELECT segment_id, score FROM segments WHERE ns = ");
    sql.push_str(&literal(p.ns.as_str()));
    if let Some(t) = p.time {
        let _ = write!(sql, " AND start_ms BETWEEN {} AND {}", t.from_ms, t.to_ms);
    }
    if !p.participants.is_empty() {
        let _ = write!(sql, " AND participants HAS ALL {}", list(&p.participants));
    }
    if !p.concepts_all.is_empty() {
        let _ = write!(sql, " AND concepts HAS ALL {}", list(&p.concepts_all));
    }
    if !p.concepts_any.is_empty() {
        let _ = write!(sql, " AND concepts HAS ANY {}", list(&p.concepts_any));
    }
    if let Some(a) = p.affect {
        let _ = write!(
            sql,
            " AND valence BETWEEN {} AND {} AND activation BETWEEN {} AND {}",
            a.valence_min, a.valence_max, a.activation_min, a.activation_max
        );
    }
    if !p.keywords.is_empty() {
        let _ = write!(sql, " AND text MATCHES ANY {}", list(&p.keywords));
    }
    if let Some(x) = p.expand {
        let _ = write!(
            sql,
            " EXPAND {:?} DEPTH {} LEARNED {}",
            x.kind, x.depth, x.learned
        );
    }
    if let Some(v) = &p.vector {
        let _ = write!(
            sql,
            " OVERLAY VECTOR collection = {} space = {} text = {} weight = {}",
            literal(&v.collection),
            literal(&v.space),
            literal(&v.text),
            v.weight_milli
        );
    }
    let w = p.weights;
    let _ = write!(
        sql,
        " WEIGHTS time = {} concept = {} affect = {} keyword = {} graph = {}",
        w.time_milli, w.concept_milli, w.affect_milli, w.keyword_milli, w.graph_milli
    );
    let order = match p.order {
        Order::ScoreDesc => "score DESC, segment_id ASC",
        Order::TimeAsc => "start_ms ASC, segment_id ASC",
        Order::TimeDesc => "start_ms DESC, segment_id ASC",
    };
    let intent = match p.intent {
        Intent::Temporal => "temporal",
        Intent::Thematic => "thematic",
        Intent::Affective => "affective",
        Intent::Personal => "personal",
        Intent::Documentary => "documentary",
    };
    let _ = write!(sql, " INTENT {intent} ORDER BY {order} LIMIT {}", p.k);
    sql
}
