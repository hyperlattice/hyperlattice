use clap::ValueEnum;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
}

impl ShellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
        }
    }
}

pub fn script(shell: ShellKind) -> &'static str {
    match shell {
        ShellKind::Bash => BASH,
        ShellKind::Zsh => ZSH,
        ShellKind::Fish => FISH,
    }
}

const BASH: &str = r##"# Load near the end of ~/.bashrc with:
#   eval "$(hyperlattice shell-integration bash)"

__hyperlattice_urlencode() {
    local LC_ALL=C
    local input=$1 output= char byte i
    for ((i = 0; i < ${#input}; i++)); do
        char=${input:i:1}
        case $char in
            [A-Za-z0-9_./~-]) output+=$char ;;
            *)
                printf -v byte '%%%02X' "'$char"
                output+=$byte
                ;;
        esac
    done
    printf '%s' "$output"
}

__hyperlattice_shell_prompt() {
    local status=$?
    if [[ ${__hyperlattice_first_prompt:-1} == 1 ]]; then
        __hyperlattice_first_prompt=0
    else
        printf '\033]133;D;%s\007' "$status"
    fi
    printf '\033]7;file://%s%s\007' \
        "${HOSTNAME:-localhost}" \
        "$(__hyperlattice_urlencode "$PWD")"
    printf '\033]133;A\007'
    return "$status"
}

if [[ -z ${__hyperlattice_integration_loaded:-} ]]; then
    __hyperlattice_integration_loaded=1
    case $(declare -p PROMPT_COMMAND 2>/dev/null) in
        "declare -a"* | "declare -ax"*)
            PROMPT_COMMAND=(__hyperlattice_shell_prompt "${PROMPT_COMMAND[@]}")
            ;;
        "")
            PROMPT_COMMAND=__hyperlattice_shell_prompt
            ;;
        *)
            PROMPT_COMMAND="__hyperlattice_shell_prompt; ${PROMPT_COMMAND}"
            ;;
    esac
    if ((${BASH_VERSINFO[0]} > 4 || (${BASH_VERSINFO[0]} == 4 && ${BASH_VERSINFO[1]} >= 4))); then
        PS0=$'\033]133;C\007'"${PS0:-}"
    fi
    PS1=${PS1:-}'\['$'\033]133;B\007''\]'
fi
"##;

const ZSH: &str = r##"# Load near the end of ~/.zshrc with:
#   eval "$(hyperlattice shell-integration zsh)"

__hyperlattice_urlencode() {
    emulate -L zsh
    setopt localoptions nomultibyte
    local input=$1 output= char byte i
    for ((i = 1; i <= ${#input}; i++)); do
        char=${input[i]}
        case $char in
            [A-Za-z0-9_./~-]) output+=$char ;;
            *)
                printf -v byte '%%%02X' "'$char"
                output+=$byte
                ;;
        esac
    done
    printf '%s' "$output"
}

__hyperlattice_precmd() {
    local status=$?
    if [[ ${__hyperlattice_first_prompt:-1} == 1 ]]; then
        __hyperlattice_first_prompt=0
    else
        print -rn -- $'\e]133;D;'$status$'\a'
    fi
    print -rn -- $'\e]7;file://'${HOST:-localhost}$(__hyperlattice_urlencode "$PWD")$'\a'
    print -rn -- $'\e]133;A\a'
}

__hyperlattice_preexec() {
    print -rn -- $'\e]133;C\a'
}

if [[ -z ${__hyperlattice_integration_loaded:-} ]]; then
    __hyperlattice_integration_loaded=1
    autoload -Uz add-zsh-hook
    add-zsh-hook precmd __hyperlattice_precmd
    add-zsh-hook preexec __hyperlattice_preexec
    PS1=${PS1:-}'%{'$'\e]133;B\a''%}'
fi
"##;

const FISH: &str = r##"# Load from ~/.config/fish/config.fish with:
#   hyperlattice shell-integration fish | source

function __hyperlattice_cwd_uri
    set -l host localhost
    if type -q hostname
        set host (hostname)
    end
    printf 'file://%s%s' $host (string escape --style=url -- $PWD)
end

function __hyperlattice_prompt --on-event fish_prompt
    printf '\033]7;%s\a' (__hyperlattice_cwd_uri)
    printf '\033]133;A\a'
end

function __hyperlattice_preexec --on-event fish_preexec
    printf '\033]133;C\a'
end

function __hyperlattice_postexec --on-event fish_postexec
    printf '\033]133;D;%s\a' $status
end
"##;

#[cfg(test)]
mod tests {
    use super::{ShellKind, script};

    #[test]
    fn scripts_report_directories_and_command_lifecycle() {
        for shell in [ShellKind::Bash, ShellKind::Zsh, ShellKind::Fish] {
            let text = script(shell);
            assert!(
                text.contains("]7;file://") || (text.contains("]7;") && text.contains("file://")),
                "{text}"
            );
            assert!(text.contains("133;A"), "{text}");
            assert!(text.contains("133;C"), "{text}");
            assert!(text.contains("133;D"), "{text}");
            assert!(!text.contains('\u{1b}'), "scripts should stay printable");
        }
    }

    #[test]
    fn bash_and_zsh_mark_input_after_the_prompt() {
        assert!(script(ShellKind::Bash).contains("133;B"));
        assert!(script(ShellKind::Zsh).contains("133;B"));
    }
}
