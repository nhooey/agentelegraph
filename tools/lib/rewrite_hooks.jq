walk(
  if type == "object" and (.command | type) == "string" and (.command | startswith("agentelegraph hook")) then
    .command = ($prefix + (.command | ltrimstr("agentelegraph hook")))
  else
    .
  end
)
