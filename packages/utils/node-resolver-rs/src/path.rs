use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// Whether `normalize_path` would return `path` unchanged.
#[cfg(unix)]
fn is_normalized(path: &Path) -> bool {
  use std::os::unix::ffi::OsStrExt;
  let bytes = path.as_os_str().as_bytes();
  !bytes.ends_with(b"/")
    && bytes
      .split(|b| *b == b'/')
      .enumerate()
      .all(|(index, segment)| match segment {
        b"" => index == 0,
        b"." | b".." => false,
        _ => true,
      })
}

#[cfg(not(unix))]
fn is_normalized(_path: &Path) -> bool {
  false
}

pub fn normalize_path(path: &Path) -> PathBuf {
  if is_normalized(path) {
    return path.to_path_buf();
  }

  normalize_path_components(path)
}

fn normalize_path_components(path: &Path) -> PathBuf {
  // Normalize path components to resolve ".." and "." segments.
  // https://github.com/rust-lang/cargo/blob/fede83ccf973457de319ba6fa0e36ead454d2e20/src/cargo/util/paths.rs#L61
  let mut components = path.components().peekable();
  let mut ret = if let Some(c @ Component::Prefix(..)) = components.peek().cloned() {
    components.next();
    PathBuf::from(c.as_os_str())
  } else {
    PathBuf::new()
  };

  for component in components {
    match component {
      Component::Prefix(..) => unreachable!(),
      Component::RootDir => {
        ret.push(component.as_os_str());
      }
      Component::CurDir => {}
      Component::ParentDir => {
        ret.pop();
      }
      Component::Normal(c) => {
        ret.push(c);
      }
    }
  }

  ret
}

pub fn resolve_path<A: AsRef<Path>, B: AsRef<Path>>(base: A, subpath: B) -> PathBuf {
  let subpath = subpath.as_ref();
  let mut components = subpath.components().peekable();
  if subpath.is_absolute() || matches!(components.peek(), Some(Component::Prefix(..))) {
    return subpath.to_path_buf();
  }

  let mut ret = base.as_ref().to_path_buf();
  ret.pop();
  for component in subpath.components() {
    match component {
      Component::Prefix(..) | Component::RootDir => unreachable!(),
      Component::CurDir => {}
      Component::ParentDir => {
        ret.pop();
      }
      Component::Normal(c) => {
        ret.push(c);
      }
    }
  }

  ret
}

#[cfg(test)]
mod tests {
  use pretty_assertions::assert_eq;

  use super::*;

  #[test]
  fn normalize_path_fast_path_matches_component_normalization() {
    let inputs = [
      "",
      "/",
      "//",
      "a",
      "a/b",
      "/a/b/c.js",
      "/a/b/",
      "/a//b",
      "/a/./b",
      "/a/../b",
      "./a",
      "../a",
      "a/.",
      "a/..",
      "/.a/..b/...c/.d.js",
      "/a/b/node_modules/@scope/pkg/package.json",
    ];
    for input in inputs {
      let path = Path::new(input);
      assert_eq!(
        normalize_path(path),
        normalize_path_components(path),
        "input: {input:?}"
      );
    }
  }
}
