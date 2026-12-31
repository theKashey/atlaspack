use std::{
  borrow::Cow,
  collections::BTreeMap,
  path::{Path, PathBuf},
};

use glob_match::glob_match_with_captures;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::ops::Range;

use crate::Specifier;

#[derive(Deserialize, Serialize, Clone, PartialEq, Debug)]
#[serde(untagged)]
pub enum AliasValue {
  Specifier(Specifier),
  Bool(bool),
  Global { global: String },
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(transparent)]
pub struct AliasMap {
  map: IndexMap<Specifier, AliasValue>,
}

impl From<&BTreeMap<String, String>> for AliasMap {
  fn from(value: &BTreeMap<String, String>) -> AliasMap {
    let mut alias_map = IndexMap::new();

    for (key, value) in value {
      let key_spec = Specifier::from(key.as_str());
      let value_spec = AliasValue::Specifier(Specifier::from(value.as_str()));
      alias_map.insert(key_spec, value_spec);
    }

    AliasMap::new(alias_map)
  }
}

impl AliasMap {
  pub fn new(map: IndexMap<Specifier, AliasValue>) -> Self {
    Self { map }
  }

  pub fn get(&self, specifier: &Specifier) -> Option<&AliasValue> {
    self.map.get(specifier)
  }

  pub fn resolve_alias(&self, specifier: &Specifier) -> Option<Cow<'_, AliasValue>> {
    if self.map.is_empty() {
      return None;
    }

    if let Some(alias) = self.lookup_alias(specifier) {
      return Some(alias);
    }

    if let Specifier::Package(package, subpath) = specifier
      && let Some(alias) = self.lookup_alias(&Specifier::Package(package.clone(), String::from("")))
    {
      match alias.as_ref() {
        AliasValue::Specifier(base) => {
          // Join the subpath back onto the resolved alias.
          match base {
            Specifier::Package(base_pkg, base_subpath) => {
              let subpath = if !base_subpath.is_empty() && !subpath.is_empty() {
                format!("{}/{}", base_subpath, subpath)
              } else if !subpath.is_empty() {
                subpath.clone()
              } else {
                return Some(alias);
              };
              return Some(Cow::Owned(AliasValue::Specifier(Specifier::Package(
                base_pkg.clone(),
                subpath,
              ))));
            }
            Specifier::Relative(path) => {
              if subpath.is_empty() {
                return Some(alias);
              } else {
                return Some(Cow::Owned(AliasValue::Specifier(Specifier::Relative(
                  path.join(subpath),
                ))));
              }
            }
            Specifier::Absolute(path) => {
              if subpath.is_empty() {
                return Some(alias);
              } else {
                return Some(Cow::Owned(AliasValue::Specifier(Specifier::Absolute(
                  path.join(subpath),
                ))));
              }
            }
            Specifier::Tilde(path) => {
              if subpath.is_empty() {
                return Some(alias);
              } else {
                return Some(Cow::Owned(AliasValue::Specifier(Specifier::Tilde(
                  path.join(subpath),
                ))));
              }
            }
            _ => return Some(alias),
          }
        }
        _ => return Some(alias),
      };
    }

    None
  }

  pub fn is_empty(&self) -> bool {
    self.map.is_empty()
  }

  fn lookup_alias(&self, specifier: &Specifier) -> Option<Cow<'_, AliasValue>> {
    if let Some(value) = self.map.get(specifier) {
      return Some(Cow::Borrowed(value));
    }

    // This loop runs for every probe of every resolution, so it avoids allocating per entry.
    let specifier_path = match specifier {
      Specifier::Relative(path) | Specifier::Absolute(path) | Specifier::Tilde(path) => {
        Some(path.as_os_str().to_string_lossy())
      }
      _ => None,
    };
    let mut specifier_package_path: Option<String> = None;
    let mut key_package_path = String::new();

    // Match glob aliases.
    for (key, value) in &self.map {
      let key_path;
      let (glob, path): (&str, &str) = match (key, specifier) {
        (Specifier::Relative(glob), Specifier::Relative(_))
        | (Specifier::Absolute(glob), Specifier::Absolute(_))
        | (Specifier::Tilde(glob), Specifier::Tilde(_)) => {
          key_path = glob.as_os_str().to_string_lossy();
          let path = specifier_path.as_deref().unwrap_or_default();
          if is_literal_glob(&key_path) && key_path != path {
            continue;
          }
          (&key_path, path)
        }
        (Specifier::Package(module_a, glob), Specifier::Package(module_b, path))
          if module_a == module_b =>
        {
          if is_literal_glob(glob) && glob != path {
            continue;
          }
          (glob, path)
        }
        (Specifier::Package(module_a, subpath_a), Specifier::Package(module_b, subpath_b)) => {
          // Glob could be in the package name, e.g. "@internal/*"
          if is_literal_glob(module_a)
            && is_literal_glob(subpath_a)
            && !joined_eq(module_a, subpath_a, module_b, subpath_b)
          {
            continue;
          }
          key_package_path.clear();
          key_package_path.push_str(module_a);
          key_package_path.push('/');
          key_package_path.push_str(subpath_a);
          let path =
            specifier_package_path.get_or_insert_with(|| format!("{}/{}", module_b, subpath_b));
          (&key_package_path, path)
        }
        _ => continue,
      };

      if let Some(captures) = glob_match_with_captures(glob, path) {
        let res = match value {
          AliasValue::Specifier(specifier) => AliasValue::Specifier(match specifier {
            Specifier::Relative(r) => {
              Specifier::Relative(replace_path_captures(r, path, &captures)?)
            }
            Specifier::Absolute(r) => {
              Specifier::Absolute(replace_path_captures(r, path, &captures)?)
            }
            Specifier::Tilde(r) => Specifier::Tilde(replace_path_captures(r, path, &captures)?),
            Specifier::Package(module, subpath) => Specifier::Package(
              module.clone(),
              replace_captures(subpath, path, &captures).to_string(),
            ),
            _ => return Some(Cow::Borrowed(value)),
          }),
          _ => return Some(Cow::Borrowed(value)),
        };

        return Some(Cow::Owned(res));
      }
    }

    None
  }
}

/// Whether `glob_match` treats `glob` as a plain string, i.e. it only matches a byte-identical
/// path. On Windows a `/` in a glob also matches `\`, so globs containing it are not literal there.
fn is_literal_glob(glob: &str) -> bool {
  !glob.bytes().any(|b| {
    matches!(
      b,
      b'*' | b'?' | b'[' | b']' | b'{' | b'}' | b',' | b'\\' | b'!'
    ) || (cfg!(windows) && b == b'/')
  })
}

/// Compares `"{module_a}/{subpath_a}"` with `"{module_b}/{subpath_b}"` without allocating.
fn joined_eq(module_a: &str, subpath_a: &str, module_b: &str, subpath_b: &str) -> bool {
  module_a.len() + subpath_a.len() == module_b.len() + subpath_b.len()
    && module_a
      .bytes()
      .chain(std::iter::once(b'/'))
      .chain(subpath_a.bytes())
      .eq(
        module_b
          .bytes()
          .chain(std::iter::once(b'/'))
          .chain(subpath_b.bytes()),
      )
}

fn replace_path_captures(s: &Path, path: &str, captures: &Vec<Range<usize>>) -> Option<PathBuf> {
  Some(PathBuf::from(replace_captures(
    s.as_os_str().to_str()?,
    path,
    captures,
  )))
}

/// Inserts captures matched in a glob against `path` using a pattern string.
/// Replacements are inserted using JS-like $N syntax, e.g. $1 for the first capture.
#[allow(clippy::ptr_arg)]
fn replace_captures(s: &str, path: &str, captures: &Vec<Range<usize>>) -> String {
  let mut res = s.to_string();
  let bytes = s.as_bytes();
  for (idx, _) in s.match_indices('$').rev() {
    let mut end = idx;
    while end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
      end += 1;
    }

    if end != idx
      && let Ok(capture_index) = s[idx + 1..end + 1].parse::<usize>()
      && capture_index > 0
      && capture_index - 1 < captures.len()
    {
      res.replace_range(idx..end + 1, &path[captures[capture_index - 1].clone()]);
    }
  }

  res
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn literal_globs_only_match_identical_paths() {
    use pretty_assertions::assert_eq;

    let globs = [
      "foo",
      "foo/bar",
      "@scope/pkg",
      "@scope/pkg/",
      "lib/test.js",
      "a.b-c_d~e",
      "foo/*",
      "foo/**",
      "!foo",
      "foo?",
      "[ab]",
      "{a,b}",
      "a\\b",
    ];
    let paths = [
      "",
      "foo",
      "foo/",
      "foo/bar",
      "foo//bar",
      "@scope/pkg",
      "@scope/pkg/",
      "lib/test.js",
      "a.b-c_d~e",
      "a",
      "b",
      "fooo",
    ];
    for glob in globs {
      if !is_literal_glob(glob) {
        continue;
      }
      for path in paths {
        assert_eq!(
          glob_match_with_captures(glob, path).is_some(),
          glob == path,
          "glob: {glob:?}, path: {path:?}"
        );
      }
    }
    assert!(is_literal_glob("@scope/pkg"));
    assert!(!is_literal_glob("@internal/*"));
  }

  #[test]
  fn test_joined_eq() {
    assert!(joined_eq("a", "b/c", "a", "b/c"));
    assert!(joined_eq("a", "b/c", "a/b", "c"));
    assert!(joined_eq("@s/p", "", "@s/p", ""));
    assert!(!joined_eq("a", "b", "a", "c"));
    assert!(!joined_eq("a", "", "a", "/"));
  }

  #[allow(clippy::single_range_in_vec_init)]
  #[test]
  fn test_replace_captures() {
    assert_eq!(
      replace_captures("test/$1/$2", "foo/bar/baz", &vec![4..7, 8..11]),
      "test/bar/baz"
    );
    assert_eq!(
      replace_captures("test/$1/$2", "foo/bar/baz", &vec![4..7]),
      "test/bar/$2"
    );
    assert_eq!(
      replace_captures("test/$1/$2/$3", "foo/bar/baz", &vec![4..7, 8..11]),
      "test/bar/baz/$3"
    );
    assert_eq!(
      replace_captures("test/$1/$2/$", "foo/bar/baz", &vec![4..7, 8..11]),
      "test/bar/baz/$"
    );
    assert_eq!(
      replace_captures("te$st/$1/$2", "foo/bar/baz", &vec![4..7, 8..11]),
      "te$st/bar/baz"
    );
  }
}
