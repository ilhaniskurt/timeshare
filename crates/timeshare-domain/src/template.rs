use crate::ids::ServiceName;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// Values available to `{...}` placeholders in config templates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateVars {
    pub port: Option<u16>,
    pub scheme: String,
    pub checkout: PathBuf,
    pub state_dir: PathBuf,
    pub services: BTreeMap<ServiceName, (u16, String)>,
}

/// Why a template could not be rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// A placeholder that is not a known variable (or needs a port that is not set).
    Unknown(String),
    /// `{services.<name>.…}` names a service that is not in the vars.
    MissingService(ServiceName),
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "unknown template variable `{name}`"),
            Self::MissingService(name) => {
                write!(f, "template refers to unknown service `{}`", name.0)
            }
        }
    }
}

impl std::error::Error for TemplateError {}

/// Substitutes `{...}` placeholders; `{{` and `}}` are literal braces.
pub fn render(template: &str, vars: &TemplateVars) -> Result<String, TemplateError> {
    let mut out = String::new();
    for segment in segments(template) {
        match segment {
            Segment::Text(text) => out.push_str(&text),
            Segment::Var(inner) => out.push_str(&resolve(&inner, vars)?),
            Segment::Unclosed(rest) => return Err(TemplateError::Unknown(rest)),
        }
    }
    Ok(out)
}

/// Distinct service names in order of first appearance. Escaped braces and
/// malformed placeholders are ignored (`render` reports those).
pub fn referenced_services(template: &str) -> Vec<ServiceName> {
    let mut names: Vec<ServiceName> = Vec::new();
    for segment in segments(template) {
        if let Segment::Var(inner) = segment
            && let Some((name, _)) = service_ref(&inner)
        {
            let name = ServiceName(name.to_owned());
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

enum Segment {
    Text(String),
    Var(String),
    Unclosed(String),
}

fn segments(template: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        let after = chars.as_str();
        match (c, after.strip_prefix(c)) {
            ('{' | '}', Some(tail)) => {
                text.push(c);
                chars = tail.chars();
            }
            ('{', None) => {
                if !text.is_empty() {
                    out.push(Segment::Text(std::mem::take(&mut text)));
                }
                if let Some((inner, tail)) = after.split_once('}') {
                    out.push(Segment::Var(inner.to_owned()));
                    chars = tail.chars();
                } else {
                    out.push(Segment::Unclosed(after.to_owned()));
                    return out;
                }
            }
            _ => text.push(c),
        }
    }
    if !text.is_empty() {
        out.push(Segment::Text(text));
    }
    out
}

/// Splits `services.<name>.<field>` into `(name, field)`.
fn service_ref(inner: &str) -> Option<(&str, &str)> {
    let (name, field) = inner.strip_prefix("services.")?.rsplit_once('.')?;
    matches!(field, "port" | "url").then_some((name, field))
}

fn resolve(inner: &str, vars: &TemplateVars) -> Result<String, TemplateError> {
    let unknown = || TemplateError::Unknown(inner.to_owned());
    match inner {
        "port" => Ok(vars.port.ok_or_else(unknown)?.to_string()),
        "scheme" => Ok(vars.scheme.clone()),
        "url" => {
            let port = vars
                .port
                .ok_or_else(|| TemplateError::Unknown("port".into()))?;
            Ok(format!("{}://localhost:{port}", vars.scheme))
        }
        "checkout" => Ok(vars.checkout.to_string_lossy().into_owned()),
        "state_dir" => Ok(vars.state_dir.to_string_lossy().into_owned()),
        _ => {
            let (name, field) = service_ref(inner).ok_or_else(unknown)?;
            let key = ServiceName(name.to_owned());
            let (port, url) = vars
                .services
                .get(&key)
                .ok_or(TemplateError::MissingService(key))?;
            Ok(if field == "port" {
                port.to_string()
            } else {
                url.clone()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    fn vars() -> TemplateVars {
        TemplateVars {
            port: Some(7078),
            scheme: "https".into(),
            checkout: "/work/app".into(),
            state_dir: "/state/inst".into(),
            services: BTreeMap::from([(
                ServiceName("api".into()),
                (7001, "http://localhost:7001".to_owned()),
            )]),
        }
    }

    #[test]
    fn renders_all_variables() -> TestResult {
        let t =
            "{port} {scheme} {url} {checkout} {state_dir} {services.api.port} {services.api.url}";
        assert_eq!(
            render(t, &vars())?,
            "7078 https https://localhost:7078 /work/app /state/inst 7001 http://localhost:7001"
        );
        Ok(())
    }

    #[test]
    fn url_is_scheme_localhost_port() -> TestResult {
        assert_eq!(render("{url}", &vars())?, "https://localhost:7078");
        Ok(())
    }

    #[test]
    fn unknown_variable_errors() {
        assert_eq!(
            render("a {nope} b", &vars()),
            Err(TemplateError::Unknown("nope".into()))
        );
        assert_eq!(
            render("{services.api.host}", &vars()),
            Err(TemplateError::Unknown("services.api.host".into()))
        );
        assert_eq!(
            render("x {port", &vars()),
            Err(TemplateError::Unknown("port".into()))
        );
        let mut no_port = vars();
        no_port.port = None;
        assert_eq!(
            render("{port}", &no_port),
            Err(TemplateError::Unknown("port".into()))
        );
        assert_eq!(
            render("{url}", &no_port),
            Err(TemplateError::Unknown("port".into()))
        );
    }

    #[test]
    fn lone_closing_brace_passes_through() -> TestResult {
        assert_eq!(render("a } b", &vars())?, "a } b");
        Ok(())
    }

    #[test]
    fn empty_service_name_is_missing_service() {
        assert_eq!(
            render("{services..port}", &vars()),
            Err(TemplateError::MissingService(ServiceName(String::new())))
        );
    }

    #[test]
    fn service_without_field_is_unknown() {
        assert_eq!(
            render("{services.api}", &vars()),
            Err(TemplateError::Unknown("services.api".into()))
        );
    }

    #[test]
    fn missing_service_errors() {
        assert_eq!(
            render("{services.x.port}", &vars()),
            Err(TemplateError::MissingService(ServiceName("x".into())))
        );
    }

    #[test]
    fn escaped_braces_survive() -> TestResult {
        assert_eq!(render("{{\"p\": {port}}}", &vars())?, "{\"p\": 7078}");
        assert_eq!(render("{{services.x.port}}", &vars())?, "{services.x.port}");
        Ok(())
    }

    #[test]
    fn referenced_services_lists_names() {
        let t = "{services.b.port} {services.a.url} {services.b.url} {{services.z.port}} {port}";
        assert_eq!(
            referenced_services(t),
            vec![ServiceName("b".into()), ServiceName("a".into())]
        );
    }

    #[test]
    fn error_display_names_the_problem() {
        assert_eq!(
            TemplateError::Unknown("nope".into()).to_string(),
            "unknown template variable `nope`"
        );
        assert_eq!(
            TemplateError::MissingService(ServiceName("x".into())).to_string(),
            "template refers to unknown service `x`"
        );
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    fn vars(port: Option<u16>) -> TemplateVars {
        TemplateVars {
            port,
            scheme: "https".into(),
            checkout: "/work/app".into(),
            state_dir: "/state/inst".into(),
            services: BTreeMap::new(),
        }
    }

    fn escape(text: &str) -> String {
        text.replace('{', "{{").replace('}', "}}")
    }

    fn service_name() -> impl Strategy<Value = String> {
        "[a-z][a-z0-9-]{0,6}"
    }

    proptest! {
        #[test]
        fn never_panics_on_brace_heavy_input(template in r"[a-z{}.\- ]{0,40}") {
            let rendered = render(&template, &vars(Some(1)));
            let has_brace = template.contains('{');
            prop_assert!(rendered.is_ok() || has_brace);
            let _ = referenced_services(&template);
        }

        #[test]
        fn text_without_braces_renders_unchanged(text in "[^{}]{0,40}") {
            prop_assert_eq!(render(&text, &vars(None)), Ok(text));
        }

        #[test]
        fn escaped_braces_render_as_the_original(text in ".{0,30}") {
            prop_assert_eq!(render(&escape(&text), &vars(None)), Ok(text));
        }

        #[test]
        fn the_port_fills_in_between_plain_text(
            before in "[^{}]{0,10}",
            after in "[^{}]{0,10}",
            port in any::<u16>(),
        ) {
            let template = format!("{before}{{port}}{after}");
            prop_assert_eq!(
                render(&template, &vars(Some(port))),
                Ok(format!("{before}{port}{after}"))
            );
        }

        #[test]
        fn an_unknown_name_is_reported_as_written(name in "[a-z_]{1,8}") {
            prop_assume!(!["port", "scheme", "url", "checkout", "state_dir"].contains(&name.as_str()));
            let template = format!("{{{name}}}");
            prop_assert_eq!(
                render(&template, &vars(Some(1))),
                Err(TemplateError::Unknown(name))
            );
        }

        #[test]
        fn service_placeholders_resolve_to_that_service(
            services in prop::collection::btree_map(
                service_name(),
                (any::<u16>(), "[a-z:/0-9]{1,12}"),
                1..4,
            ),
        ) {
            let mut v = vars(None);
            v.services = services
                .iter()
                .map(|(name, (port, url))| (ServiceName(name.clone()), (*port, url.clone())))
                .collect();
            for (name, (port, url)) in &services {
                prop_assert_eq!(
                    render(&format!("{{services.{name}.port}}"), &v),
                    Ok(port.to_string())
                );
                prop_assert_eq!(
                    render(&format!("{{services.{name}.url}}"), &v),
                    Ok(url.clone())
                );
            }
        }

        #[test]
        fn a_missing_service_is_named(name in service_name()) {
            prop_assert_eq!(
                render(&format!("{{services.{name}.port}}"), &vars(None)),
                Err(TemplateError::MissingService(ServiceName(name)))
            );
        }

        #[test]
        fn referenced_services_are_distinct_and_in_first_use_order(
            uses in prop::collection::vec(
                (service_name(), prop::sample::select(vec!["port", "url"])),
                0..8,
            ),
        ) {
            let template = uses
                .iter()
                .map(|(name, field)| format!("{{services.{name}.{field}}}"))
                .collect::<Vec<_>>()
                .join(" ");
            let mut expected: Vec<ServiceName> = Vec::new();
            for (name, _) in &uses {
                let name = ServiceName(name.clone());
                if !expected.contains(&name) {
                    expected.push(name);
                }
            }
            prop_assert_eq!(referenced_services(&template), expected);
        }
    }
}
