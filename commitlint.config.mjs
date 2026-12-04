// Commit messages follow Conventional Commits (https://www.conventionalcommits.org/),
// checked by the `commit-msg` hook in `.cargo-husky/hooks` and in CI by the
// `Commit messages` workflow. Run it by hand with:
//
//     npx -p @commitlint/cli@21 -p @commitlint/config-conventional@21 commitlint --from origin/develop
export default {
    extends: ["@commitlint/config-conventional"],
    rules: {
        // The subject limit from `.cursor/rules/git-flow.mdc`.
        "subject-max-length": [2, "always", 50],
        // Bodies may quote long paths, URLs and test output.
        "body-max-line-length": [0],
        // `Co-Authored-By:` and other trailers may be long.
        "footer-max-line-length": [0],
    },
};
