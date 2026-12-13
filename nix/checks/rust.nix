{
  craneBuild,
}:
{
  agentelegraph-clippy = craneBuild.clippy;
  agentelegraph-tests = craneBuild.nextest;
}
