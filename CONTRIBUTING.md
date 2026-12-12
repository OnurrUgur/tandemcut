# Contributing to TandemCut

Thanks for your interest. TandemCut is pre-alpha, so the most useful things right now are ideas, use cases and feedback on the [v1 plan](docs/v1-plan.md) and the [project format](docs/project-format.md).

## Ways to help

- **Tell us what you would use it for.** Open an issue with the "Feature or idea" template.
- **Report a bug** with the "Bug report" template once there is code to run.
- **Send a pull request.** For anything bigger than a small fix, open an issue first so we can agree on the direction before you spend time on it.

## Pull requests

- Branch from `main`. All changes reach `main` through a pull request and are squash-merged.
- Keep a pull request to one topic. Small pull requests get reviewed faster.
- Add or update tests for behavior you change.
- Workflows from forks run only after a maintainer approves them.

A pull request will not be accepted if it:

- adds a workflow that uses `pull_request_target`, or one that needs repository secrets to run on outside contributions,
- uses a GitHub Action that is not pinned to a full commit SHA,
- adds binary files or build output without a clear reason,
- adds a dependency with a license that does not fit MIT / Apache-2.0.

## Security

Never report a security problem in a public issue or pull request. See [SECURITY.md](SECURITY.md).

Never commit secrets (tokens, keys, environment files). If you did by accident, tell us right away and rotate the secret; removing the commit is not enough.

## License

TandemCut is dual licensed under [MIT](LICENSE-MIT) and [Apache-2.0](LICENSE-APACHE). Unless you state otherwise, any contribution you submit is licensed under both, without additional terms or conditions.

## Conduct

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).
