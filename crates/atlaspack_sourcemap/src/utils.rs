// Based on https://github.com/getsentry/rust-sourcemap/blob/master/src/utils.rs
use std::borrow::Cow;
use std::iter::repeat_n;

pub fn is_abs_path(s: &str) -> bool {
  if s.starts_with('/') || s.starts_with('\\') {
    return true;
  } else if s.len() > 3 {
    let b = s.as_bytes();
    if b[1] == b':'
      && (b[2] == b'/' || b[2] == b'\\')
      && ((b[0] >= b'a' && b[0] <= b'z') || (b[0] >= b'A' && b[0] <= b'Z'))
    {
      return true;
    }
  }

  // fallback to false
  false
}

fn chunk_path(p: &str) -> impl Iterator<Item = &str> + Clone {
  p.split(['/', '\\']).filter(|x| !x.is_empty() && *x != ".")
}

fn push_segment(out: &mut String, segment: &str) {
  if !out.is_empty() {
    out.push('/');
  }
  out.push_str(segment);
}

// Helper function to calculate the path from a base file to a target file.
#[cfg(test)]
pub fn make_relative_path(base: &str, target: &str) -> String {
  relative_path(base, target).into_owned()
}

/// `make_relative_path`, borrowing `target` when it is already a normalised relative path,
/// which is the case for sources taken from another map with the same project root.
pub(crate) fn relative_path<'a>(base: &str, target: &'a str) -> Cow<'a, str> {
  let target = if target.len() >= 7 && target.as_bytes()[..7].eq_ignore_ascii_case(b"file://") {
    &target[7..]
  } else {
    target
  };

  if !is_abs_path(target) {
    if target.contains(':')
      || (!target.contains('\\') && target.split('/').all(|s| !s.is_empty() && s != "."))
    {
      return Cow::Borrowed(target);
    }
    let mut out = String::with_capacity(target.len());
    for segment in chunk_path(target) {
      push_segment(&mut out, segment);
    }
    return Cow::Owned(out);
  }

  let prefix_len = chunk_path(base)
    .zip(chunk_path(target))
    .take_while(|(b, t)| b == t)
    .count();
  let parents = chunk_path(base).count() - prefix_len;
  let mut out = String::with_capacity(target.len() + parents * 3);
  for segment in repeat_n("..", parents).chain(chunk_path(target).skip(prefix_len)) {
    push_segment(&mut out, segment);
  }
  Cow::Owned(out)
}

#[test]
fn test_make_relative_path() {
  assert_eq!(
    &make_relative_path("/foo/bar", "/foo/bar/baz.map"),
    "baz.map"
  );
  assert_eq!(
    &make_relative_path("/foo/bar/.", "/foo/bar/baz.map"),
    "baz.map"
  );
  assert_eq!(
    &make_relative_path("/foo/bar", "/foo/baz.map"),
    "../baz.map"
  );
  assert_eq!(&make_relative_path("/some/abs/path", "foo.js"), "foo.js");
  assert_eq!(
    &make_relative_path("C:\\blah\\sub", "C:\\blah\\foo.js"),
    "../foo.js"
  );
  assert_eq!(&make_relative_path("/", "./test.js"), "test.js");
}

#[test]
fn relative_path_matches_previous_implementation() {
  fn previous(base: &str, target: &str) -> String {
    fn chunk(p: &str) -> Vec<&str> {
      p.split(&['/', '\\'][..])
        .filter(|x| !x.is_empty() && *x != ".")
        .collect()
    }
    let mut target_str = target;
    if target.to_ascii_lowercase().starts_with("file://") {
      target_str = &target[7..];
    }
    if !is_abs_path(target_str) {
      if target_str.contains(':') {
        String::from(target_str)
      } else {
        chunk(target_str).join("/")
      }
    } else {
      let target_path = chunk(target_str);
      let base_dir = chunk(base);
      let prefix_len = base_dir
        .iter()
        .zip(target_path.iter())
        .take_while(|(a, b)| a == b)
        .count();
      let mut rel_list: Vec<&str> = repeat_n("..", base_dir.len() - prefix_len).collect();
      rel_list.extend_from_slice(&target_path[prefix_len..]);
      rel_list.join("/")
    }
  }

  let bases = [
    "",
    "/",
    "/app",
    "/app/",
    "/app/./sub",
    "C:\\app\\sub",
    "/a/b/c/d",
    "//x//y/",
  ];
  let targets = [
    "",
    ".",
    "./",
    "a.js",
    "./a.js",
    "src/a.js",
    "src//a.js",
    "src/./a.js",
    "src/a.js/",
    "src\\a.js",
    "../a.js",
    "../../x/../a.js",
    "webpack://pkg/a.js",
    "C:\\app\\a.js",
    "c:/app/sub/a.js",
    "/app/a.js",
    "/app/sub/a.js",
    "/app/sub",
    "/app",
    "/",
    "//app//sub/./a.js",
    "\\app\\sub\\a.js",
    "/other/a.js",
    "/a/b/c/d/e/f.js",
    "/a/b/x.js",
    "file:///app/sub/a.js",
    "FILE:///app/a.js",
    "File://rel/a.js",
    "file://",
    "file:/app/a.js",
    "/app/caf\u{e9}/\u{1f600}.js",
    "caf\u{e9}/./x.js",
  ];
  for base in bases {
    for target in targets {
      assert_eq!(
        relative_path(base, target),
        previous(base, target),
        "base {base:?} target {target:?}"
      );
    }
  }
}
