# ZDOTDIR is private to this new shell. Do not edit the user's startup files.
if [[ -n $HAYATTY_ZDOTDIR ]]; then
  export ZDOTDIR=$HAYATTY_ZDOTDIR
else
  unset ZDOTDIR
fi
unset HAYATTY_ZDOTDIR
[[ -r "${ZDOTDIR:-$HOME}/.zshrc" ]] && source "${ZDOTDIR:-$HOME}/.zshrc"
autoload -Uz add-zsh-hook
_hayatty_precmd() {
  local code=$?
  printf '\033]133;D;%s\a\033]133;A;cwd=%s\a' "$code" "$PWD"
  local mark=$'%{\033]133;B\a%}'
  [[ "$PROMPT" == *"$mark" ]] || PROMPT+="$mark"
}
_hayatty_preexec() { printf '\033]133;C\a' }
add-zsh-hook precmd _hayatty_precmd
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
    region_highlight=("${(@)region_highlight:#* memo=hayatty}")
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

_hayatty_accept() {
  emulate -L zsh
  local REPLY=$POSTDISPLAY
  if [[ -z $REPLY || $CURSOR != ${#BUFFER} || $REPLY != "${_hayatty_suffix-$POSTDISPLAY}" ]]; then
    zle "${_hayatty_original[$KEYS]}"
    return
  fi
  [[ $KEYS == $'\t' ]] || _hayatty_step "$BUFFER$POSTDISPLAY" "${#BUFFER}"
  LBUFFER+=$REPLY
  POSTDISPLAY=${POSTDISPLAY#"$REPLY"}
  (( $+_hayatty_suffix )) && _hayatty_suffix=$POSTDISPLAY
  return 0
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
