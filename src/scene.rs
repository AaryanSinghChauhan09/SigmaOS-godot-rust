//! Godot scene model: `.tscn` text-scene parser, node tree, and
//! signal/connection model (godot-rust/gdext conventions).
#![forbid(unsafe_code)]
use std::collections::BTreeMap;

/// A parsed `.tscn` file.
#[derive(Debug, Clone, Default)]
pub struct Scene {
    /// `[gd_scene load_steps=N format=3 uid="..."]` header attrs.
    pub load_steps: Option<usize>,
    pub format: Option<u32>,
    pub uid: Option<String>,
    /// ExtResource references: id → (type, path).
    pub ext_resources: BTreeMap<String, ExtResource>,
    /// SubResource definitions: id → kind.
    pub sub_resources: BTreeMap<String, SubResource>,
    /// Node tree roots.
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone)]
pub struct ExtResource {
    pub kind: String, // "Script", "Texture2D", ...
    pub path: String,
    pub uid: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SubResource {
    pub kind: String, // "Animation", "Curve2D", ...
    pub script: Option<String>,
    pub props: BTreeMap<String, Value>,
}

/// One node in the scene tree.
#[derive(Debug, Clone)]
pub struct Node {
    /// Node name (last path component).
    pub name: String,
    /// Type from `type="..."` (e.g. "Node2D", "Sprite2D");
    /// None for plain Node roots in some formats.
    pub type_name: Option<String>,
    /// Instance script path (`script = ExtResource(...)`).
    pub script: Option<String>,
    /// Parent index into `nodes` (None = root).
    pub parent: Option<usize>,
    /// Property assignments.
    pub props: BTreeMap<String, Value>,
    /// Signal connections declared on this node.
    pub connections: Vec<Connection>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
    /// ExtResource("id") reference.
    ExtRef(String),
    /// SubResource("id") reference.
    SubRef(String),
    /// Vector/array literal kept raw.
    Raw(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Connection {
    pub signal: String,
    /// Target node index.
    pub target: usize,
    /// Target method/callable.
    pub method: String,
    /// Optional binds array (raw).
    pub binds: Vec<Value>,
    /// Connection flags (e.g. "CONNECT_DEFERRED").
    pub flags: u32,
}

/// Parse a `.tscn` file (Godot 4 text format).
pub fn parse(text: &str) -> Result<Scene, ParseError> {
    let mut scene = Scene::default();
    let mut current_node: Option<usize> = None;
    let mut current_section = Section::None;

    for (ln, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            current_section = match line {
                s if s.starts_with("[gd_scene") => {
                    for kv in attr_pairs(&s[1..s.len().saturating_sub(1)]) {
                        match kv.0.as_str() {
                            "load_steps" => scene.load_steps = kv.1.parse().ok(),
                            "format" => scene.format = kv.1.parse().ok(),
                            "uid" => scene.uid = Some(kv.1.trim_matches('"').to_string()),
                            _ => {}
                        }
                    }
                    Section::Header
                }
                s if s.starts_with("[ext_resource") => {
                    let mut er = ExtResource {
                        kind: String::new(),
                        path: String::new(),
                        uid: None,
                    };
                    for kv in attr_pairs(&s["[ext_resource".len()..s.len().saturating_sub(1)]) {
                        match kv.0.as_str() {
                            "type" => er.kind = unq(&kv.1),
                            "path" => er.path = unq(&kv.1),
                            "uid" => er.uid = Some(unq(&kv.1)),
                            "id" => {
                                scene.ext_resources.insert(unq(&kv.1), er.clone());
                            }
                            _ => {}
                        }
                    }
                    // id may come last; handled above via insert on "id"
                    Section::Ext
                }
                s if s.starts_with("[sub_resource") => {
                    let mut sr = SubResource {
                        kind: String::new(),
                        script: None,
                        props: BTreeMap::new(),
                    };
                    let mut id = String::new();
                    for kv in attr_pairs(&s["[sub_resource".len()..s.len().saturating_sub(1)]) {
                        match kv.0.as_str() {
                            "type" => sr.kind = unq(&kv.1),
                            "id" => id = unq(&kv.1),
                            _ => {}
                        }
                    }
                    scene.sub_resources.insert(id, sr);
                    Section::Sub
                }
                s if s.starts_with("[node") => {
                    let mut name = String::new();
                    let mut type_name = None;
                    let mut parent_path: Option<String> = None;
                    for kv in attr_pairs(&s["[node".len()..s.len().saturating_sub(1)]) {
                        match kv.0.as_str() {
                            "name" => name = unq(&kv.1),
                            "type" => type_name = Some(unq(&kv.1)),
                            "parent" => parent_path = Some(unq(&kv.1)),
                            "instance" => {}
                            _ => {}
                        }
                    }
                    let parent = parent_path.and_then(|p| find_node(&scene.nodes, &p));
                    scene.nodes.push(Node {
                        name,
                        type_name,
                        script: None,
                        parent,
                        props: BTreeMap::new(),
                        connections: Vec::new(),
                    });
                    current_node = Some(scene.nodes.len() - 1);
                    Section::Node
                }
                s if s.starts_with("[connection") => {
                    let attrs = attr_pairs(&s["[connection".len()..s.len().saturating_sub(1)]);
                    let mut conn = Connection {
                        signal: String::new(),
                        target: usize::MAX,
                        method: String::new(),
                        binds: Vec::new(),
                        flags: 0,
                    };
                    let mut from_path = String::new();
                    let mut to_path = String::new();
                    for kv in &attrs {
                        match kv.0.as_str() {
                            "signal" => conn.signal = unq(&kv.1),
                            "from" => from_path = unq(&kv.1),
                            "to" => to_path = unq(&kv.1),
                            "method" => conn.method = unq(&kv.1),
                            "flags" => conn.flags = kv.1.trim().parse().unwrap_or(0),
                            "binds" => conn.binds = parse_binds(&kv.1),
                            _ => {}
                        }
                    }
                    // tscn connection paths are scene-root-relative:
                    // "." is the root node, "./X"/"X" a child path.
                    if let Some(fi) = resolve_from_root(&scene.nodes, &from_path) {
                        conn.target =
                            resolve_from_root(&scene.nodes, &to_path).unwrap_or(usize::MAX);
                        scene.nodes[fi].connections.push(conn);
                    }
                    Section::Connection
                }
                _ => Section::Other,
            };
            continue;
        }
        // property lines: `key = value` inside node/sub_resource sections
        if let Some(eq) = line.find('=') {
            let key = line[..eq].trim().to_string();
            let val = parse_value(line[eq + 1..].trim());
            match current_section {
                Section::Node => {
                    if let Some(ni) = current_node {
                        if key == "script" {
                            if let Value::ExtRef(id) = &val {
                                scene.nodes[ni].script =
                                    scene.ext_resources.get(id).map(|e| e.path.clone());
                            }
                        } else {
                            scene.nodes[ni].props.insert(key, val);
                        }
                    }
                }
                Section::Sub => {
                    // last sub_resource id
                    if let Some((_, sr)) = scene.sub_resources.iter_mut().last() {
                        sr.props.insert(key, val);
                    }
                }
                _ => {}
            }
        }
        let _ = ln;
    }
    Ok(scene)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Section {
    None,
    Header,
    Ext,
    Sub,
    Node,
    Connection,
    Other,
}

/// Extract `key = value` or `key=value` pairs from a bracket header.
fn attr_pairs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut in_str = false;
    for c in s.chars() {
        match c {
            '"' => {
                in_str = !in_str;
                cur.push(c);
            }
            '(' | '[' | '{' if !in_str => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' if !in_str => {
                depth -= 1;
                cur.push(c);
            }
            ' ' | ',' if !in_str && depth == 0 => {
                if !cur.trim().is_empty() {
                    if let Some(eq) = cur.find('=') {
                        out.push((
                            cur[..eq].trim().to_string(),
                            cur[eq + 1..].trim().to_string(),
                        ));
                    }
                    cur.clear();
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        if let Some(eq) = cur.find('=') {
            out.push((
                cur[..eq].trim().to_string(),
                cur[eq + 1..].trim().to_string(),
            ));
        }
    }
    out
}

fn unq(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(s)
        .to_string()
}

fn parse_value(s: &str) -> Value {
    let s = s.trim();
    if s == "true" {
        return Value::Bool(true);
    }
    if s == "false" {
        return Value::Bool(false);
    }
    if let Some(rest) = s
        .strip_prefix("ExtResource(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return Value::ExtRef(rest.trim().trim_matches('"').to_string());
    }
    if let Some(rest) = s
        .strip_prefix("SubResource(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return Value::SubRef(rest.trim().trim_matches('"').to_string());
    }
    if s.starts_with('"') || s.starts_with('\'') {
        return Value::Str(unq(s));
    }
    if let Ok(n) = s.parse::<f64>() {
        if s.chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '+')
        {
            return Value::Num(n);
        }
    }
    Value::Raw(s.to_string())
}

fn parse_binds(s: &str) -> Vec<Value> {
    s.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .filter(|p| !p.trim().is_empty())
        .map(parse_value)
        .collect()
}

/// Resolve a scene-root-relative NodePath: "." = root,
/// "./A/B" or "A/B" = descend by node names.
fn resolve_from_root(nodes: &[Node], path: &str) -> Option<usize> {
    let path = path.trim().trim_matches('"');
    let root = nodes.iter().position(|n| n.parent.is_none()).unwrap_or(0);
    let mut cur = root;
    let mut rest = path;
    if rest == "." {
        return Some(cur);
    }
    rest = rest.trim_start_matches("./");
    for comp in rest.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        cur = nodes
            .iter()
            .position(|n| n.name == comp && n.parent == Some(cur))
            .or_else(|| nodes.iter().position(|n| n.name == comp))?;
    }
    Some(cur)
}

/// Find node index by `parent` path like `"."`, `"./Player"`, `"../x"`.
fn find_node(nodes: &[Node], path: &str) -> Option<usize> {
    let path = path.trim().trim_matches('"');
    // resolve relative path against root list: "." = last node, "./X" = child
    if path == "." {
        return nodes.len().checked_sub(1);
    }
    let stripped = path.trim_start_matches("./");
    if stripped != path {
        // child of "." → look for name under last node's subtree
        let parent_idx = nodes.len().checked_sub(1)?;
        return find_by_name(nodes, parent_idx, stripped);
    }
    // absolute-ish path: last component lookup
    let name = path.rsplit('/').next().unwrap_or(path);
    nodes.iter().position(|n| n.name == name)
}

fn find_by_name(nodes: &[Node], _root: usize, name: &str) -> Option<usize> {
    // simple name search (parent paths in tscn are positional;
    // name-based fallback is adequate for the model)
    nodes.iter().position(|n| n.name == name)
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseError {
    /// Reserved for future strict validation.
    Invalid,
}

/// Collect all signal connections in the scene.
pub fn all_connections(scene: &Scene) -> Vec<(usize, &Connection)> {
    scene
        .nodes
        .iter()
        .enumerate()
        .flat_map(|(i, n)| n.connections.iter().map(move |c| (i, c)))
        .collect()
}

/// Node lookup by name.
pub fn find_by_name_pub<'a>(scene: &'a Scene, name: &str) -> Option<&'a Node> {
    scene.nodes.iter().find(|n| n.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSCN: &str = "\
[gd_scene load_steps=3 format=3 uid=\"uid://abc\"]

[ext_resource type=\"Script\" path=\"res://player.gd\" id=\"1\"]

[sub_resource type=\"Animation\" id=\"Animation_1\"]
length = 1.0

[node name=\"Main\" type=\"Node2D\"]

[node name=\"Player\" type=\"CharacterBody2D\" parent=\".\"]
script = ExtResource(\"1\")
speed = 200.0
dead = false

[connection signal=\"health_changed\" from=\"Player\" to=\".\" method=\"_on_health\"]
";

    #[test]
    fn parses_header_and_resources() {
        let s = parse(TSCN).unwrap();
        assert_eq!(s.load_steps, Some(3));
        assert_eq!(s.format, Some(3));
        assert_eq!(s.uid.as_deref(), Some("uid://abc"));
        assert!(s.ext_resources.contains_key("1"));
        assert!(s.sub_resources.contains_key("Animation_1"));
    }

    #[test]
    fn parses_nodes_and_props() {
        let s = parse(TSCN).unwrap();
        assert_eq!(s.nodes.len(), 2);
        let player = &s.nodes[1];
        assert_eq!(player.name, "Player");
        assert_eq!(player.type_name.as_deref(), Some("CharacterBody2D"));
        assert_eq!(player.parent, Some(0));
        assert_eq!(player.script.as_deref(), Some("res://player.gd"));
        assert_eq!(player.props["speed"], Value::Num(200.0));
        assert_eq!(player.props["dead"], Value::Bool(false));
    }

    #[test]
    fn parses_connections() {
        let s = parse(TSCN).unwrap();
        let conns = all_connections(&s);
        assert_eq!(conns.len(), 1);
        let (_, c) = conns[0];
        assert_eq!(c.signal, "health_changed");
        assert_eq!(c.method, "_on_health");
        assert_eq!(c.target, 0);
    }

    #[test]
    fn finds_nodes() {
        let s = parse(TSCN).unwrap();
        assert_eq!(find_by_name_pub(&s, "Player").unwrap().name, "Player");
        assert!(find_by_name_pub(&s, "Nope").is_none());
    }
}
