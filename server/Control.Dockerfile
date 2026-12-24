# The control image (`worker`): the dispatcher pass and the conductor step, Go commands on the Lambda OS-only
# runtime with git, which GitHub and GitLab snapshots and publication run. Build only from the filtered context
# created by scripts/cloud/context.mjs, with the executables scripts/cloud/build-go.mjs built from it as the
# named context `milo-executables`: the same bytes a zip of the same commit would hold. No Node.js enters the
# image and nothing compiles in it.

# The base is pinned by its digest, and with it the Amazon Linux release (system-release 2023.12.20261109) whose
# repository dnf reads, so git and its dependencies resolve to the same packages on every build. git is named by
# its exact version in that release: a base update that no longer offers it fails the build instead of shipping
# another git. Only git-core is installed, without documentation or weak dependencies: the control steps use
# plumbing commands and the HTTPS transport, never the Perl-based porcelain the full git package pulls in. git
# is installed before the executables, so its layer stays cached across commits. The executables are read-only
# whatever mode the build host gave them.
FROM --platform=linux/arm64 public.ecr.aws/lambda/provided:al2023@sha256:481e3ef0e0771fcb9db8a7e88415b3f1d1852b6da563b5e2cea5e379a9b392d3 AS git
RUN dnf install -y --nodocs --setopt=install_weak_deps=0 git-core-2.50.1-1.amzn2023.0.1 && dnf clean all

# The local installation's control services, which the development Compose file runs as containers (its `app`
# profile) on this same base and git: the API, the worker, the schema and bucket preparation, the console's
# same-origin server and the operator tool, with the built console as the named context `milo-web`. A release
# never builds this stage: it builds the last one, `control`, which takes nothing from it.
FROM git AS local
COPY --from=milo-executables --chmod=0555 api worker schema local-objects local-console operator /opt/milo/bin/
COPY --from=milo-web . /opt/milo/web/
WORKDIR /var/task
ENTRYPOINT []
CMD ["/opt/milo/bin/api", "--listen", "127.0.0.1:4310"]

FROM git AS control
COPY --from=milo-executables --chmod=0555 dispatcher conductor-step /opt/milo/bin/
ARG MILO_REVISION
RUN case "$MILO_REVISION" in *[!0-9a-f]*|'') exit 1 ;; esac \
    && [ "${#MILO_REVISION}" -eq 40 ] \
    && printf '%s\n' "$MILO_REVISION" > /opt/milo/revision \
    && chmod 0444 /opt/milo/revision
LABEL org.opencontainers.image.revision=$MILO_REVISION
WORKDIR /var/task
# Each function's image command names its executable, which talks to the Lambda Runtime API itself.
ENTRYPOINT []
CMD ["/opt/milo/bin/dispatcher"]
