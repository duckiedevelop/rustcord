//! Tokenizes message content once, on arrival, so redraws never re-parse.
//! ponytail: emoji, mentions, links and code only; bold/italic stay as typed.
use crate::discord::Id;

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
	Text(String),
	Emoji { id: Id, animated: bool, name: String },
	User(Id),
	Channel(Id),
	Role,
	Link(String),
	Code(String),
}

pub fn parse(s: &str) -> Vec<Part> {
	let mut out = Vec::new();
	let mut text = String::new();
	let mut i = 0;
	let b = s.as_bytes();
	let flush = |text: &mut String, out: &mut Vec<Part>| {
		if !text.is_empty() {
			out.push(Part::Text(std::mem::take(text)));
		}
	};
	while i < b.len() {
		let rest = &s[i..];
		if let Some(code) = rest.strip_prefix("```")
			&& let Some(end) = code.find("```")
		{
			flush(&mut text, &mut out);
			let body = &code[..end];
			// Drop a language tag on the first line.
			let body = match body.split_once('\n') {
				Some((lang, tail)) if !lang.contains(' ') && !lang.is_empty() => tail,
				_ => body,
			};
			out.push(Part::Code(body.trim_end_matches('\n').to_owned()));
			i += 6 + end;
			continue;
		}
		if rest.starts_with("https://") || rest.starts_with("http://") {
			flush(&mut text, &mut out);
			let end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == ')').unwrap_or(rest.len());
			out.push(Part::Link(rest[..end].to_owned()));
			i += end;
			continue;
		}
		if rest.starts_with('<')
			&& let Some(end) = rest.find('>')
			&& let Some(part) = tag(&rest[1..end])
		{
			flush(&mut text, &mut out);
			out.push(part);
			i += end + 1;
			continue;
		}
		let ch = rest.chars().next().unwrap();
		text.push(ch);
		i += ch.len_utf8();
	}
	flush(&mut text, &mut out);
	out
}

/// One-line text for previews: custom emoji become `:name:` instead of raw `<:name:id>`.
pub fn plain(s: &str) -> String {
	parse(s)
		.into_iter()
		.map(|p| match p {
			Part::Text(t) | Part::Link(t) | Part::Code(t) => t,
			Part::Emoji { name, .. } => format!(":{name}:"),
			Part::User(_) => "@user".into(),
			Part::Channel(_) => "#channel".into(),
			Part::Role => "@role".into(),
		})
		.collect::<String>()
		.replace('\n', " ")
}

fn tag(inner: &str) -> Option<Part> {
	let id = |s: &str| s.parse::<Id>().ok();
	if let Some(r) = inner.strip_prefix("@&") {
		return id(r).map(|_| Part::Role);
	}
	if let Some(r) = inner.strip_prefix('@') {
		return id(r.trim_start_matches('!')).map(Part::User);
	}
	if let Some(r) = inner.strip_prefix('#') {
		return id(r).map(Part::Channel);
	}
	let (animated, r) = match inner.strip_prefix("a:") {
		Some(r) => (true, r),
		None => (false, inner.strip_prefix(':')?),
	};
	let (name, eid) = r.split_once(':')?;
	Some(Part::Emoji { id: id(eid)?, animated, name: name.to_owned() })
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn tokenizes() {
		let p = parse("hi <@!12> <a:wave:34> see https://x.y/z ok ```rs\nfn a(){}\n``` <#5>");
		assert_eq!(p[0], Part::Text("hi ".into()));
		assert_eq!(p[1], Part::User(12));
		assert_eq!(p[3], Part::Emoji { id: 34, animated: true, name: "wave".into() });
		assert_eq!(p[5], Part::Link("https://x.y/z".into()));
		assert_eq!(p[7], Part::Code("fn a(){}".into()));
		assert_eq!(p[9], Part::Channel(5));
		assert_eq!(parse("a < b"), vec![Part::Text("a < b".into())]);
		assert_eq!(plain("hi <:pog:12>\nyo"), "hi :pog: yo");
	}
}
