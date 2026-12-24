# Hayatty starts zsh with ZDOTDIR set to a directory that holds nothing but this file. Put
# the user's value back before anything else is read: /etc/zshrc and the user's own files
# then see what they see in any other terminal, and may set ZDOTDIR themselves.
if [[ -n $HAYATTY_ZDOTDIR ]]; then
  export ZDOTDIR=$HAYATTY_ZDOTDIR
else
  unset ZDOTDIR
fi
unset HAYATTY_ZDOTDIR

# The integration builds on the hooks, plugins and key bindings that those files set up, so
# it starts right before the first prompt. zsh runs periodic hooks after all precmd hooks,
# and .zshrc hardly ever replaces their list, as it may do with precmd_functions.
_hayatty_first_prompt() {
  emulate -L zsh
  periodic_functions=(${periodic_functions:#_hayatty_first_prompt})
  [[ $PERIOD == 86399 ]] && unset PERIOD
  _hayatty_integrate
  _hayatty_precmd
  unfunction _hayatty_integrate _hayatty_first_prompt
}
periodic_functions+=(_hayatty_first_prompt)
# They need PERIOD. The user's own value works as well.
: ${PERIOD:=86399}

[[ -r "${ZDOTDIR:-$HOME}/.zshenv" ]] && source "${ZDOTDIR:-$HOME}/.zshenv"
