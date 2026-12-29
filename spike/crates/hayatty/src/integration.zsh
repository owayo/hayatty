autoload -Uz add-zsh-hook
_hayatty_precmd() {
  local code=$?
  (( ${#_hayatty_images[@]} )) && _hayatty_withdraw_images
  printf '\033]133;D;%s\a\033]133;A;cwd=%s\a' "$code" "$PWD"
  local mark=$'%{\033]133;B\a%}'
  [[ "$PROMPT" == *"$mark" ]] || PROMPT+="$mark"
  # powerlevel10k moves its own hook to the end before every prompt and builds PROMPT there,
  # which drops the mark. Go behind it again for the next prompt.
  [[ ${precmd_functions[-1]} == _hayatty_precmd ]] ||
    precmd_functions=("${(@)precmd_functions[@]:#_hayatty_precmd}" _hayatty_precmd)
  # Leave a value alone that is read-only or would not be kept as it is.
  case ${(t)PROMPT_EOL_MARK-} in
    (''|scalar|scalar-export)
      [[ ${PROMPT_EOL_MARK-} == "$_hayatty_end"* ]] ||
        typeset -g PROMPT_EOL_MARK="$_hayatty_end${PROMPT_EOL_MARK-%B%S%#%s%b}" ;;
  esac
}
# Before precmd runs, zsh writes PROMPT_EOL_MARK ('%') and fills the line with spaces. After
# output without a final newline, both stay on the screen. End the output in front of them.
# The value may be exported. A shell started from this one has a higher SHLVL, and must not
# end the command that started it.
typeset -g _hayatty_end="%($((SHLVL + 1))L.."$'%{\033]133;D;%?\a%})'
# preexec gets the line as the history will keep it: HIST_REDUCE_BLANKS has removed blanks,
# and line breaks after a backslash. This hook sees it before that, but after expansions
# such as '!!'.
typeset -g _hayatty_line=
_hayatty_addhistory() {
  emulate -L zsh
  _hayatty_line=${1%$'\n'}
  # Any other status keeps the line out of the history.
  return 0
}
_hayatty_preexec() {
  _hayatty_mark_command "${_hayatty_line:-$1}"
  _hayatty_line=
  [[ $3 != *claude* ]] || _hayatty_offer_images "$3"
}
# On screen, the right prompt and the continuation prompts are mixed in with the command.
# Send the command as well, so that the terminal can tell them apart. The mark itself is
# always sent.
_hayatty_mark_command() {
  emulate -L zsh -o extendedglob -o no_multibyte
  local url MATCH MBEGIN MEND
  {
    (( ${#1} > 4000 )) || url=${1//(#m)[^a-zA-Z0-9\/._~-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
  } always {
    # The terminal ignores a mark of more than 4096 bytes.
    (( ${#url} > 4000 )) && url=
    printf '\033]133;C%s\a' "${url:+;cmdline_url=$url}"
  }
}
# Claude Code previews images only in terminals it knows by name, unless told that the
# terminal can draw them and that previews are wanted. Say so for a direct launch only: the
# claim would be false for whatever runs in tmux, or in another terminal started from this
# shell.
typeset -ga _hayatty_images=()
_hayatty_offer_images() {
  emulate -L zsh
  (( $+TMUX || $+STY )) && return
  _hayatty_starts_claude "$1" || return
  local name
  for name in CLAUDE_CODE_FORCE_TERMINAL_IMAGES CLAUDE_CODE_IMAGE_THUMBNAILS; do
    # The user's own value wins, even one that this very line sets.
    [[ -v $name || $1 == *$name* ]] && continue
    export $name=1
    _hayatty_images+=($name)
  done
}
_hayatty_withdraw_images() {
  emulate -L zsh
  local name
  for name in $_hayatty_images; do
    # Leave a value that a function on the line has exported.
    [[ ${(P)name} == 1 ]] && unset $name
  done
  _hayatty_images=()
}
_hayatty_starts_claude() {
  emulate -L zsh -o extendedglob
  local word
  local -i start=1 found=0
  for word in ${(z)1[1,4096]}; do
    case $word in
      (';'|';;'|'&&'|'||'|'|'|'|&'|'&'|'&|'|'&!'|'('|'{'|'!'|if|then|elif|else|while|until|do|time)
        start=1; continue ;;
    esac
    (( start )) || continue
    word=${(Q)word}
    [[ $word == [[:alpha:]_][[:alnum:]_]#=* ]] && continue
    case ${word:t} in
      (tmux|screen|zellij) return 1 ;;
      (claude|claude[-_.]*) found=1 start=0 ;;
      (command|exec|env|nohup|noglob|nocorrect|caffeinate|-*) ;;
      (*) start=0 ;;
    esac
  done
  (( found ))
}
add-zsh-hook precmd _hayatty_precmd
add-zsh-hook zshaddhistory _hayatty_addhistory
add-zsh-hook preexec _hayatty_preexec

# zsh-turbo owns the prediction, list and key bindings when installed.
if (( $+widgets[_zsh_turbo_accept_tab] && $+widgets[_zsh_turbo_accept_right] )); then
  ZSH_TURBO_KEY_TAB=full
  ZSH_TURBO_KEY_RIGHT=step
  return 0
fi

# Reuse zsh-autosuggestions when present. Otherwise look up a recent single
# line in zsh's own history without copying it or starting another process.
if (( $+functions[_zsh_autosuggest_start] )); then
  ZSH_AUTOSUGGEST_IGNORE_WIDGETS+=(_hayatty_accept)
else
  zmodload zsh/parameter || return 0
  autoload -Uz add-zle-hook-widget
  typeset -g _hayatty_suffix=''
  _hayatty_clear() {
    [[ $POSTDISPLAY == "$_hayatty_suffix" ]] && POSTDISPLAY=''
    _hayatty_suffix=''
    region_highlight=("${(@)region_highlight[@]:#* memo=hayatty}")
  }
  _hayatty_suggest() {
    emulate -L zsh
    _hayatty_clear
    [[ -n $BUFFER && -z $POSTDISPLAY && $CURSOR == ${#BUFFER} && $KEYMAP != vicmd ]] || return 0
    local -i event
    local candidate
    for (( event=HISTCMD-1; event>0 && event>=HISTCMD-200; --event )); do
      candidate=${history[$event]-}
      if [[ $candidate == "$BUFFER"?* && $candidate != *[[:cntrl:]]* ]]; then
        POSTDISPLAY=${candidate#"$BUFFER"}
        _hayatty_suffix=$POSTDISPLAY
        region_highlight+=("${#BUFFER} ${#candidate} fg=8 memo=hayatty")
        break
      fi
    done
    return 0
  }
  add-zle-hook-widget line-pre-redraw _hayatty_suggest
  add-zle-hook-widget line-finish _hayatty_clear
fi

# Scan from the start to preserve quoting across multiple path steps.
_hayatty_step() {
  emulate -L zsh
  local text=$1 quote='' c
  local -i start=$2 i seen=0
  for (( i=1; i<=${#text}; ++i )); do
    c=$text[i]
    if [[ $c == '\' && $quote != "'" ]]; then
      (( ++i ))
    elif [[ $c == '"' || $c == "'" ]]; then
      if [[ -z $quote ]]; then quote=$c; elif [[ $quote == "$c" ]]; then quote=''; fi
    elif [[ $c == / ]] && (( i > start )); then
      if (( seen )); then (( ++i )); break; fi
      continue
    elif [[ -z $quote && $c == [[:space:]] ]]; then
      (( seen )) && break
      continue
    fi
    (( i > start )) && seen=1
  done
  REPLY=${text[start+1,i-1]}
}

_hayatty_accept_suggestion() {
  emulate -L zsh
  local REPLY=$POSTDISPLAY
  if [[ -z $REPLY || $CURSOR != ${#BUFFER} || $REPLY != "${_hayatty_suffix-$POSTDISPLAY}" ]]; then
    return 1
  fi
  [[ $KEYS == $'\t' ]] || _hayatty_step "$BUFFER$POSTDISPLAY" "${#BUFFER}"
  LBUFFER+=$REPLY
  POSTDISPLAY=${POSTDISPLAY#"$REPLY"}
  (( $+_hayatty_suffix )) && _hayatty_suffix=$POSTDISPLAY
  return 0
}
_hayatty_accept() {
  # The user's completion widget must see their options, including AUTO_CD and GLOB_DOTS.
  _hayatty_accept_suggestion || zle "${_hayatty_original[$KEYS]-undefined-key}"
}
zle -N _hayatty_accept
typeset -gA _hayatty_original
() {
  local seq binding
  for seq in $'\t' $'\e[C' $'\eOC'; do
    binding=$(bindkey "$seq")
    binding=${binding##* }
    [[ -n $widgets[$binding] ]] || continue
    _hayatty_original[$seq]=$binding
    bindkey "$seq" _hayatty_accept
  done
}
