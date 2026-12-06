//! The class Bazel's JVM rules run when `test_class` / `main_class` is not set. Ports of HG
//! `java/intellij.bazel.java.common/src/sync/workspace/languages/jvm/{DerivedEntryPointClass,BazelConventionalRoots}.kt`,
//! themselves copies of rules_java `_primary_class` / `_java_segments` and rules_kotlin `kt_jvm_junit_test_impl`.

const JAVA_ROOTS: &[&str] = &["java", "javatests", "src", "testsrc"];
const NESTED_JAVA_ROOTS: &[&str] = &["java", "javatests"];
const TOP_LEVEL_PACKAGES: &[&str] = &["com", "org", "net"];
const MAVEN_SOURCE_SETS: &[&str] = &["main", "test"];
const MAVEN_SOURCE_ROOTS: &[&str] = &["java", "resources"];
const KOTLIN_SPLIT_STRINGS: &[&str] =
    &["src/test/java/", "src/test/kotlin/", "javatests/", "kotlin/", "java/", "test/"];

fn seg<'a>(s: &[&'a str], i: usize) -> Option<&'a str> {
    s.get(i).copied()
}

/// `src/main/java` → index of `java` when `src` is at `src_idx`.
fn maven_root_index(s: &[&str], src_idx: usize) -> Option<usize> {
    let set = seg(s, src_idx + 1)?;
    let root = seg(s, src_idx + 2)?;
    (MAVEN_SOURCE_SETS.contains(&set) && MAVEN_SOURCE_ROOTS.contains(&root)).then_some(src_idx + 2)
}

/// HG `BazelConventionalRoots.javaRootIndex` (rules_java `_java_segments`).
pub(crate) fn java_root_index(s: &[&str]) -> Option<usize> {
    let first = s.iter().position(|x| JAVA_ROOTS.contains(x))?;
    let first_is_src = seg(s, first) == Some("src");
    if first != 0 && !first_is_src {
        return Some(first);
    }
    let last_index = s.len().checked_sub(1)?;
    let nested = (first + 1..last_index).find(|&i| match seg(s, i) {
        Some("src") => true,
        Some(x) if NESTED_JAVA_ROOTS.contains(&x) => first_is_src,
        _ => false,
    });
    let first_maven = if first_is_src { maven_root_index(s, first) } else { None };
    let Some(nested) = nested else { return Some(first_maven.unwrap_or(first)) };
    if seg(s, nested + 1).is_some_and(|x| TOP_LEVEL_PACKAGES.contains(&x)) {
        Some(first_maven.unwrap_or(nested))
    } else if seg(s, nested) == Some("src") {
        Some(maven_root_index(s, nested).unwrap_or(first))
    } else {
        Some(first_maven.unwrap_or(first))
    }
}

/// The class name below the Java root of `path` segments (`None` without a root or with nothing below it).
fn java_class_name(path: &[&str]) -> Option<String> {
    let segments: Vec<&str> = path.iter().copied().filter(|x| !x.is_empty()).collect();
    let root = java_root_index(&segments)?;
    let rest: Vec<&str> = segments.iter().skip(root + 1).copied().collect();
    if rest.is_empty() { None } else { Some(rest.join(".")) }
}

/// `pkg` and `name` of a display label (`//a/b:c` → (`a/b`, `c`)); the repo part is dropped.
fn split_label(label: &str) -> (&str, &str) {
    let l = label.split_once("//").map_or(label, |(_, rest)| rest);
    l.split_once(':').unwrap_or((l, l.rsplit('/').next().unwrap_or(l)))
}

/// HG `rulesJavaPrimaryClass`: `<target name>.java` among the sources gives the class from its path, else the class
/// from the package path + target name.
pub(crate) fn rules_java_primary_class(label: &str, srcs: &[String]) -> Option<String> {
    let (pkg, name) = split_label(label);
    let primary = format!("{name}.java");
    if let Some(src) = srcs.iter().find(|s| s.rsplit('/').next() == Some(primary.as_str())) {
        let stem = src.strip_suffix(".java").unwrap_or(src);
        return java_class_name(&stem.split('/').collect::<Vec<_>>());
    }
    let mut segs: Vec<&str> = pkg.split('/').collect();
    segs.extend(name.split('/'));
    java_class_name(&segs)
}

/// HG `rulesKotlinTestClass` (rules_kotlin `kt_jvm_junit_test_impl`).
pub(crate) fn rules_kotlin_test_class(label: &str, srcs: &[String]) -> Option<String> {
    let (pkg, name) = split_label(label);
    let prefix = format!("{pkg}/");
    let mut test_class: Option<String> = None;
    for src in srcs {
        let stripped = src.replace(&prefix, "");
        if stripped.split('.').next() != Some(name) {
            continue;
        }
        let Some(splitter) = KOTLIN_SPLIT_STRINGS.iter().find(|s| src.contains(*s)) else { continue };
        let after = src.split_once(splitter).map_or("", |(_, a)| a);
        test_class = Some(after.split('.').next().unwrap_or("").replace('/', "."));
    }
    test_class.filter(|c| !c.is_empty())
}

/// The class a `.java`/`.kt` file's top-level class has by its path (`java/com/x/Foo.java` → `com.x.Foo`).
pub(crate) fn class_from_path(ws_rel_path: &str) -> Option<String> {
    let stem = ws_rel_path.rsplit_once('.').map_or(ws_rel_path, |(s, _)| s);
    java_class_name(&stem.split('/').collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(p: &str) -> Option<usize> {
        java_root_index(&p.split('/').collect::<Vec<_>>())
    }

    #[test]
    fn java_roots_like_rules_java() {
        assert_eq!(root("java/com/foo/Foo.java"), Some(0));
        assert_eq!(root("svc/src/main/java/com/foo/Foo.java"), Some(3));
        assert_eq!(root("app/src/com/foo/Foo.java"), Some(1));
        assert_eq!(root("a/javatests/com/foo/FooTest.java"), Some(1));
        assert_eq!(root("src/java/com/foo/Foo.java"), Some(1));
        assert_eq!(root("src/main/java/com/foo/Foo.java"), Some(2));
        assert_eq!(root("java/x/src/com/foo/Foo.java"), Some(2));
        assert_eq!(root("java/x/src/main/java/Foo.java"), Some(4));
        assert_eq!(root("foo/bar/Baz.java"), None);
    }

    #[test]
    fn primary_class() {
        let srcs = vec!["java/com/example/FooTest.java".to_string(), "java/com/example/Util.java".to_string()];
        assert_eq!(
            rules_java_primary_class("//java/com/example:FooTest", &srcs).as_deref(),
            Some("com.example.FooTest")
        );
        assert_eq!(rules_java_primary_class("//java/com/example:other", &srcs).as_deref(), Some("com.example.other"));
        assert_eq!(rules_java_primary_class("//tests:other", &srcs), None);
        assert_eq!(class_from_path("src/main/java/com/x/Main.java").as_deref(), Some("com.x.Main"));
    }

    #[test]
    fn kotlin_test_class() {
        let srcs = vec!["src/test/kotlin/com/x/LibTest.kt".to_string()];
        assert_eq!(rules_kotlin_test_class("//src/test/kotlin/com/x:LibTest", &srcs).as_deref(), Some("com.x.LibTest"));
        assert_eq!(rules_kotlin_test_class("//src/test/kotlin/com/x:test", &srcs), None);
        let srcs = vec!["kotlin/LibTest.kt".to_string()];
        assert_eq!(rules_kotlin_test_class("//kotlin:test", &srcs), None);
    }
}
