## Coding pipeline (Aftersight)

This project runs its stories with an Aftersight coding pipeline through the loader in your client
configuration; nothing of it is in this repository. Before you set it up or run a story, read the runbook
and follow it. The repository is private, so fetch it with your `gh` login:
`gh api repos/Performant-Labs/aftersight/contents/docs/runbooks/pipeline-for-agents.md --jq .content | base64 -d`

- Server: the Aftersight server on the pipeline host, project `gridops`, at the https origin the operator gives you.
  `https://127.0.0.1:3443` is a different server on each machine, so don't assume it. Before each run, check the host
  (`hostname`) and the server your link or environment names (`aftersight link --list`, `AFTERSIGHT_SERVER_URL`); run a
  story only on the pipeline host, against its server. The operator sets `AFTERSIGHT_API_TOKEN`, you never do.
- `mergeMode` is `manual`: the pipeline stops at a green pull request, and the operator approves each merge.
- The `aftersight` command is one file of a product release, fetched and checked as the runbook's R7 says
  (`gh release download <tag> -R Performant-Labs/aftersight -p aftersight.mjs -p SHA256SUMS`, then
  the named-file `sha256sum --check --strict` of R7, which fails when the file is missing); do not clone or build Aftersight to get it.
- Run a story only when the operator names the issue and the rigor.
- Never print or store a token or key; never edit gate settings or credentials, force, or move a tag.
- Check `Closes` or `Refs` in the body of a pipeline pull request.
- A failing check is a stop: report the row and message, and ask.
