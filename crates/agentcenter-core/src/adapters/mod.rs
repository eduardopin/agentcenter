//! Deteccao de processos agente. Cada agente e um arquivo com uma linha da tabela
//! ([`AdapterSpec`]); agente que precisa de regra propria implementa [`Adapter`].
//!
//! Agente que roda dentro de um interpretador (`comm` = `node`, `python3`...)
//! so e reconhecivel pelo argv: [`Registry::detect_with`] le a cmdline nesse caso
//! e pergunta a [`Adapter::matches_hosted`]. Ideia de olhar o "alvo" do
//! interpretador (script ou `-m modulo`) e nao a cmdline inteira, para que um
//! processo que so menciona o agente nos argumentos nao vire agente: agtop
//! (MIT, `src/matchers.rs` @ 7876b33, `match_head`).

pub mod agy;
pub mod aider;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod cursor_agent;
pub mod gemini;
pub mod goose;
pub mod herdr;
pub mod kiro;
pub mod opencode;
pub mod pi;

use serde::{Deserialize, Serialize};

/// Variavel que acrescenta agentes por `comm`, separados por virgula.
pub const EXTRA_AGENTS_ENV: &str = "AGENTCENTER_EXTRA_AGENTS";

/// Papel do processo detectado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    /// Agente de codigo (claude, codex, pi...).
    Agent,
    /// Multiplexador de terminais (herdr): medido como linha propria.
    Multiplexer,
}

/// Identifica um processo como agente. `exe` le o basename de `/proc/<pid>/exe`
/// sob demanda (custa uma syscall), entao so chame quando o `comm` nao bastar.
pub trait Adapter: Send + Sync {
    fn id(&self) -> &str;
    fn role(&self) -> AgentRole;
    fn matches(&self, comm: &str, exe: &mut dyn FnMut() -> Option<String>) -> bool;

    /// Reconhece o agente pelo argv quando o `comm` e de um interpretador.
    /// So chamado por [`Registry::detect_with`], depois que nenhum adapter casou
    /// por `comm`/`exe`. Padrao: nao casa.
    fn matches_hosted(&self, _cmd: &HostedCmd<'_>) -> bool {
        false
    }

    /// Nomes de argv[0] com que o binario do agente roda como ajudante dele, e nao
    /// como agente (ver [`is_helper`]). Vazio, o padrao: a cmdline de quem casou por
    /// `comm`/`exe` nem precisa ser lida.
    fn helper_argv0(&self) -> &[&str] {
        &[]
    }
}

/// Se o processo que `adapter` reconheceu por `comm`/`exe` e so um ajudante do
/// agente: o basename do argv[0] da cmdline bruta `raw` esta em
/// [`Adapter::helper_argv0`]. Ajudante nao e sessao: fica com o agente acima dele
/// ou, sem nenhum, fora de tudo. Regra unica do sampler e das acoes.
pub fn is_helper(adapter: &dyn Adapter, raw: &str) -> bool {
    let argv0 = raw.split('\0').next().unwrap_or("");
    let name = argv0.rsplit('/').next().unwrap_or(argv0);
    adapter.helper_argv0().contains(&name)
}

/// Interpretador que hospeda agentes: o `comm` e dele, o agente esta no argv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpreter {
    /// `node`, `nodejs`, `bun`.
    Node,
    /// `python`, `python3`, `python3.N`.
    Python,
}

/// Interpretador cujo `comm` e este, se for um. So nesses `comm` vale ler a
/// cmdline: os demais processos nunca custam essa leitura.
pub fn interpreter(comm: &str) -> Option<Interpreter> {
    match comm {
        "node" | "nodejs" | "bun" => Some(Interpreter::Node),
        "python" | "python3" => Some(Interpreter::Python),
        _ => comm
            .strip_prefix("python3.")
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .map(|_| Interpreter::Python),
    }
}

/// O que o interpretador executa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// Caminho do script (primeiro argumento que nao e opcao).
    Script(&'a str),
    /// `python -m <modulo>`.
    Module(&'a str),
}

/// Cmdline de um processo de interpretador, reduzida ao que identifica o agente.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostedCmd<'a> {
    pub interpreter: Interpreter,
    /// argv[0] como o processo o deixou (`exec -a` muda; nao e o executavel).
    pub argv0: &'a str,
    /// `None` em `node -e`, `python -c`, stdin ou sem argumentos.
    pub target: Option<Target<'a>>,
}

/// Opcoes do node que consomem o argumento seguinte (`node --help` da 22, as de
/// `=...`). As de valor opcional, como `--inspect`, e as do V8 so aceitam `=`.
const NODE_VALUE_FLAGS: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "-C",
    "--conditions",
    "--env-file",
    "--env-file-if-exists",
    "--allow-fs-read",
    "--allow-fs-write",
    "--build-snapshot-config",
    "--cpu-prof-dir",
    "--cpu-prof-interval",
    "--cpu-prof-name",
    "--debug-port",
    "--diagnostic-dir",
    "--disable-proto",
    "--disable-warning",
    "--dns-result-order",
    "--experimental-config-file",
    "--experimental-default-type",
    "--experimental-sea-config",
    "--experimental-test-isolation",
    "--heap-prof-dir",
    "--heap-prof-interval",
    "--heap-prof-name",
    "--heapsnapshot-near-heap-limit",
    "--heapsnapshot-signal",
    "--icu-data-dir",
    "--input-type",
    "--inspect-port",
    "--inspect-publish-uid",
    "--localstorage-file",
    "--max-http-header-size",
    "--max-old-space-size-percentage",
    "--network-family-autoselection-attempt-timeout",
    "--openssl-config",
    "--redirect-warnings",
    "--report-dir",
    "--report-directory",
    "--report-filename",
    "--report-signal",
    "--secure-heap",
    "--secure-heap-min",
    "--snapshot-blob",
    "--test-concurrency",
    "--test-coverage-branches",
    "--test-coverage-exclude",
    "--test-coverage-functions",
    "--test-coverage-include",
    "--test-coverage-lines",
    "--test-name-pattern",
    "--test-reporter",
    "--test-reporter-destination",
    "--test-shard",
    "--test-skip-pattern",
    "--test-timeout",
    "--title",
    "--tls-cipher-list",
    "--tls-keylog",
    "--trace-event-categories",
    "--trace-event-file-pattern",
    "--trace-require-module",
    "--unhandled-rejections",
    "--use-largepages",
    "--v8-pool-size",
    "--watch-kill-signal",
    "--watch-path",
];
/// Opcoes do node sem script: o codigo vem na linha (tambem como
/// `--eval=<codigo>`) ou e um comando do `package.json`.
const NODE_EVAL_FLAGS: &[&str] = &["-e", "--eval", "-p", "-pe", "--print", "--run"];
/// Opcao longa do python que consome o argumento seguinte (nao aceita `=`).
const PYTHON_VALUE_FLAG: &str = "--check-hash-based-pycs";

impl<'a> HostedCmd<'a> {
    /// `raw` e o conteudo de `/proc/<pid>/cmdline`: argumentos separados por NUL.
    pub fn parse(interpreter: Interpreter, raw: &'a str) -> Self {
        let mut args = raw.trim_end_matches('\0').split('\0');
        let argv0 = args.next().unwrap_or("");
        let target = match interpreter {
            Interpreter::Node => node_target(args),
            Interpreter::Python => python_target(args),
        };
        Self {
            interpreter,
            argv0,
            target,
        }
    }

    pub fn script(&self) -> Option<&'a str> {
        match self.target {
            Some(Target::Script(s)) => Some(s),
            _ => None,
        }
    }

    pub fn module(&self) -> Option<&'a str> {
        match self.target {
            Some(Target::Module(m)) => Some(m),
            _ => None,
        }
    }

    /// Basename do script sem `.js`/`.mjs`/`.cjs`/`.py`.
    pub fn script_name(&self) -> Option<&'a str> {
        let path = self.script()?;
        let base = path.rsplit('/').next().unwrap_or(path);
        Some(
            [".js", ".mjs", ".cjs", ".py"]
                .iter()
                .find_map(|ext| base.strip_suffix(ext))
                .unwrap_or(base),
        )
    }
}

fn node_target<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<Target<'a>> {
    while let Some(a) = args.next() {
        if a == "--" {
            return args.next().map(Target::Script);
        }
        // `-` e o script na entrada padrao: o resto sao argumentos dele.
        if a == "-" || NODE_EVAL_FLAGS.contains(&a.split('=').next().unwrap_or(a)) {
            return None;
        }
        if NODE_VALUE_FLAGS.contains(&a) {
            args.next();
            continue;
        }
        if a.starts_with('-') {
            continue;
        }
        return Some(Target::Script(a));
    }
    None
}

fn python_target<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<Target<'a>> {
    while let Some(a) = args.next() {
        let Some(flags) = a.strip_prefix('-') else {
            return Some(Target::Script(a));
        };
        if flags.is_empty() {
            return None; // script na entrada padrao
        }
        if flags.starts_with('-') {
            if a == PYTHON_VALUE_FLAG {
                args.next();
            }
            continue;
        }
        // Letras juntas (`-Im`, `-Bc`): a primeira que pede valor leva o resto
        // do argumento ou, se nao sobrou nada, o argumento seguinte.
        let Some(i) = flags.find(['c', 'm', 'W', 'X']) else {
            continue;
        };
        let rest = &flags[i + 1..];
        match flags.as_bytes()[i] {
            b'c' => return None,
            b'm' if rest.is_empty() => return args.next().map(Target::Module),
            b'm' => return Some(Target::Module(rest)),
            _ if rest.is_empty() => {
                args.next();
            }
            _ => {}
        }
    }
    None
}

/// Regras de [`Adapter::matches_hosted`] de uma linha da tabela.
#[derive(Debug)]
pub struct HostedRule {
    /// Interpretadores em que a regra vale (vazio = nao e agente hospedado).
    pub interpreters: &'static [Interpreter],
    /// Nomes de script ([`HostedCmd::script_name`]).
    pub scripts: &'static [&'static str],
    /// Modulos de `python -m`: o proprio ou um submodulo (`aider` casa `aider.main`).
    pub modules: &'static [&'static str],
    /// Script cujo caminho contem o primeiro trecho e termina no segundo.
    pub paths: &'static [(&'static str, &'static str)],
}

impl HostedRule {
    /// Agente que nao roda dentro de interpretador.
    pub const NONE: HostedRule = HostedRule {
        interpreters: &[],
        scripts: &[],
        modules: &[],
        paths: &[],
    };

    fn matches(&self, cmd: &HostedCmd<'_>) -> bool {
        if !self.interpreters.contains(&cmd.interpreter) {
            return false;
        }
        match cmd.target {
            Some(Target::Script(path)) => {
                cmd.script_name().is_some_and(|n| self.scripts.contains(&n))
                    || self
                        .paths
                        .iter()
                        .any(|(part, end)| path.contains(part) && path.ends_with(end))
            }
            Some(Target::Module(m)) => self.modules.iter().any(|x| {
                m.strip_prefix(x)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            }),
            None => false,
        }
    }
}

/// Linha da tabela de adapters.
#[derive(Debug)]
pub struct AdapterSpec {
    pub id: &'static str,
    pub role: AgentRole,
    /// `comm` exatos (o kernel trunca em 15 bytes).
    pub comms: &'static [&'static str],
    /// Basenames de executavel conferidos so quando o `comm` comeca com um deles
    /// (binario renomeado ou `comm` truncado), para nao ler `exe` de todo processo.
    pub exe_names: &'static [&'static str],
    /// Regras para quando o processo e um interpretador ([`Registry::detect_with`]).
    pub hosted: HostedRule,
    /// Ver [`Adapter::helper_argv0`].
    pub helper_argv0: &'static [&'static str],
}

impl Adapter for AdapterSpec {
    fn id(&self) -> &str {
        self.id
    }

    fn role(&self) -> AgentRole {
        self.role
    }

    fn matches(&self, comm: &str, exe: &mut dyn FnMut() -> Option<String>) -> bool {
        if self.comms.contains(&comm) {
            return true;
        }
        if self.exe_names.iter().any(|n| comm.starts_with(n)) {
            return exe().is_some_and(|e| self.exe_names.contains(&e.as_str()));
        }
        false
    }

    fn matches_hosted(&self, cmd: &HostedCmd<'_>) -> bool {
        self.hosted.matches(cmd)
    }

    fn helper_argv0(&self) -> &[&str] {
        self.helper_argv0
    }
}

/// Agente acrescentado por [`EXTRA_AGENTS_ENV`]: id = comm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraAgent {
    pub comm: String,
}

impl Adapter for ExtraAgent {
    fn id(&self) -> &str {
        &self.comm
    }

    fn role(&self) -> AgentRole {
        AgentRole::Agent
    }

    fn matches(&self, comm: &str, _exe: &mut dyn FnMut() -> Option<String>) -> bool {
        comm == self.comm
    }
}

/// Adapters embutidos, na ordem em que sao consultados.
pub fn builtin() -> Vec<Box<dyn Adapter>> {
    vec![
        Box::new(&claude::CLAUDE),
        Box::new(&codex::CODEX),
        Box::new(&pi::PI),
        Box::new(&herdr::HERDR),
        Box::new(&gemini::GEMINI),
        Box::new(&copilot::COPILOT),
        Box::new(&kiro::KIRO),
        Box::new(&opencode::OPENCODE),
        Box::new(&aider::AIDER),
        Box::new(&goose::GOOSE),
        Box::new(&cursor_agent::CURSOR_AGENT),
        Box::new(&agy::AGY),
    ]
}

impl<T: Adapter + ?Sized> Adapter for &T {
    fn id(&self) -> &str {
        (**self).id()
    }
    fn role(&self) -> AgentRole {
        (**self).role()
    }
    fn matches(&self, comm: &str, exe: &mut dyn FnMut() -> Option<String>) -> bool {
        (**self).matches(comm, exe)
    }
    fn matches_hosted(&self, cmd: &HostedCmd<'_>) -> bool {
        (**self).matches_hosted(cmd)
    }
    fn helper_argv0(&self) -> &[&str] {
        (**self).helper_argv0()
    }
}

/// Le a lista de `comm` extras ("a, b,,c" -> [a, b, c]); vazios e repetidos saem.
pub fn parse_extra_agents(value: &str) -> Vec<ExtraAgent> {
    let mut out: Vec<ExtraAgent> = Vec::new();
    for comm in value.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        if !out.iter().any(|e| e.comm == comm) {
            out.push(ExtraAgent {
                comm: comm.to_string(),
            });
        }
    }
    out
}

/// Agente reconhecido num processo, ja sem emprestimo do [`Registry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub id: String,
    pub role: AgentRole,
    /// Reconhecido pela cmdline de um interpretador, nao por `comm` ou `exe`.
    pub hosted: bool,
}

impl Detected {
    pub fn new(adapter: &dyn Adapter, hosted: bool) -> Self {
        Self {
            id: adapter.id().to_string(),
            role: adapter.role(),
            hosted,
        }
    }

    /// Filho direto do mesmo agente, os dois num interpretador: e o agente que
    /// se relancou (o gemini faz isso) ou um fork dele, nao outra sessao.
    pub fn relaunched_by(&self, parent: Option<&Detected>) -> bool {
        self.hosted && parent.is_some_and(|p| p.hosted && p.id == self.id)
    }
}

/// Conjunto de adapters consultado pela arvore. O primeiro que casa decide.
pub struct Registry {
    adapters: Vec<Box<dyn Adapter>>,
    extra: String,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            adapters: builtin(),
            extra: String::new(),
        }
    }
}

impl Registry {
    pub fn new(adapters: Vec<Box<dyn Adapter>>) -> Self {
        Self {
            adapters,
            extra: String::new(),
        }
    }

    /// Lista de `comm` extras passada a [`Registry::with_extra`], se houver.
    pub fn extra_agents(&self) -> &str {
        &self.extra
    }

    /// Embutidos mais os extras de `value` (formato de [`EXTRA_AGENTS_ENV`]).
    /// Extra com o mesmo comm de um embutido e ignorado: o embutido vence.
    pub fn with_extra(value: &str) -> Self {
        let mut r = Self {
            extra: value.to_string(),
            ..Default::default()
        };
        for extra in parse_extra_agents(value) {
            let taken = r
                .adapters
                .iter()
                .any(|a| a.matches(&extra.comm, &mut || None));
            if !taken {
                r.adapters.push(Box::new(extra));
            }
        }
        r
    }

    /// Embutidos mais os extras da variavel de ambiente, se definida.
    pub fn from_env() -> Self {
        match std::env::var(EXTRA_AGENTS_ENV) {
            Ok(v) => Self::with_extra(&v),
            Err(_) => Self::default(),
        }
    }

    pub fn ids(&self) -> Vec<&str> {
        self.adapters.iter().map(|a| a.id()).collect()
    }

    /// Adapter que reconhece o processo por `comm`/`exe`, se houver. Se ele tem
    /// [`Adapter::helper_argv0`], falta conferir [`is_helper`] com a cmdline.
    pub fn detect(
        &self,
        comm: &str,
        exe: &mut dyn FnMut() -> Option<String>,
    ) -> Option<&dyn Adapter> {
        self.adapters
            .iter()
            .find(|a| a.matches(comm, exe))
            .map(|a| a.as_ref())
    }

    /// Como [`Registry::detect`], e, se nenhum adapter casar e o `comm` for de
    /// um interpretador ([`interpreter`]), le a cmdline e consulta
    /// [`Adapter::matches_hosted`]. `cmdline` devolve o conteudo bruto de
    /// `/proc/<pid>/cmdline` (argumentos separados por NUL) e so e chamado
    /// nesse caso, ou para descartar um ajudante ([`is_helper`]) de quem ja casou.
    /// Match por `comm`/`exe` vence o do argv.
    pub fn detect_with(
        &self,
        comm: &str,
        exe: &mut dyn FnMut() -> Option<String>,
        cmdline: &mut dyn FnMut() -> Option<String>,
    ) -> Option<&dyn Adapter> {
        if let Some(a) = self.detect(comm, exe) {
            let helper =
                !a.helper_argv0().is_empty() && cmdline().is_some_and(|raw| is_helper(a, &raw));
            return (!helper).then_some(a);
        }
        let interp = interpreter(comm)?;
        self.detect_hosted(interp, &cmdline()?)
    }

    /// Agente que o interpretador `interp` executa, pela cmdline bruta `raw`.
    pub fn detect_hosted(&self, interp: Interpreter, raw: &str) -> Option<&dyn Adapter> {
        let cmd = HostedCmd::parse(interp, raw);
        self.adapters
            .iter()
            .find(|a| a.matches_hosted(&cmd))
            .map(|a| a.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(comm: &str, exe: &str, cmdline: &str) -> Option<String> {
        Registry::default()
            .detect_with(comm, &mut || Some(exe.into()), &mut || Some(cmdline.into()))
            .map(|a| a.id().to_string())
    }

    #[test]
    fn the_debug_port_value_is_not_the_script() {
        for raw in [
            "node\0--debug-port\09229\0/path/to/gemini\0",
            "node\0--debug-port=9229\0/path/to/gemini\0",
            "node\0--inspect-port\09229\0/path/to/gemini\0",
        ] {
            let cmd = HostedCmd::parse(Interpreter::Node, raw);
            assert_eq!(cmd.script(), Some("/path/to/gemini"), "{raw:?}");
            assert_eq!(
                found("node", "node", raw).as_deref(),
                Some("gemini"),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn agy_is_known_by_comm_even_after_it_updates_itself() {
        for exe in ["agy", "agy.1797966744303353233.old"] {
            assert_eq!(found("agy", exe, "agy\0").as_deref(), Some("agy"), "{exe}");
        }
        assert_eq!(found("agy-helper", "agy", "x\0").as_deref(), Some("agy"));
        assert_eq!(found("agyle", "agyle", "agyle\0"), None);
    }

    #[test]
    fn the_codex_sandbox_is_told_apart_by_argv0_only() {
        for raw in [
            "codex-linux-sandbox\0--sandbox-policy-cwd\0/w\0",
            "/home/u/.codex/tmp/codex-linux-sandbox\0--\0ls\0",
        ] {
            assert_eq!(found("codex", "codex", raw), None, "{raw:?}");
            // Aberto por um link com o nome dele: `comm` truncado, `exe` codex.
            assert_eq!(found("codex-linux-san", "codex", raw), None, "{raw:?}");
        }
        for raw in [
            "codex\0",
            "/usr/lib/chatgpt/resources/codex\0app-server\0",
            // So menciona o ajudante.
            "codex\0exec\0codex-linux-sandbox\0",
            "",
        ] {
            assert_eq!(
                found("codex", "codex", raw).as_deref(),
                Some("codex"),
                "{raw:?}"
            );
        }
        // Regra so do codex.
        assert_eq!(
            found("claude", "claude", "codex-linux-sandbox\0").as_deref(),
            Some("claude")
        );
    }

    #[test]
    fn the_command_line_is_read_only_for_agents_that_have_helpers() {
        for (comm, want) in [("codex", 1), ("claude", 0), ("agy", 0), ("bash", 0)] {
            let mut reads = 0;
            Registry::default().detect_with(comm, &mut || None, &mut || {
                reads += 1;
                None
            });
            assert_eq!(reads, want, "{comm}");
        }
    }
}
