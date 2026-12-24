package forge

import (
	"context"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/domain"
)

func TestClosesAGitHubPullUnmergedAndDeletesItsBranch(t *testing.T) {
	p := githubPublication(t)
	pull := must(p.publish(p.input(nil), nil))
	p.reset()
	authorized := 0
	gone, err := p.connector.ClosePull(context.Background(), p.connection, credential, pull, counting(&authorized))
	if err != nil || !gone {
		t.Fatalf("gone = %v, err = %v", gone, err)
	}
	if p.pulls[0].state != "closed" || p.pulls[0].merged || p.Ref("milo/task") != "" {
		t.Fatalf("pull = %+v, branch %q", p.pulls[0], p.Ref("milo/task"))
	}
	want := []string{"PATCH /repos/team/repository/pulls/1", "DELETE /repos/team/repository/git/refs/heads/milo/task"}
	if got := methodsAndPaths(p.writes()); authorized != 2 || len(got) != 2 || got[0] != want[0] || got[1] != want[1] {
		t.Fatalf("writes %v, authorized %d", got, authorized)
	}
	p.reset()
	if gone, err := p.connector.ClosePull(context.Background(), p.connection, credential, pull, nil); err != nil || !gone {
		t.Fatalf("again: gone = %v, err = %v", gone, err)
	}
	if len(p.writes()) != 0 {
		t.Fatalf("a finished cleanup wrote again: %v", methodsAndPaths(p.writes()))
	}
}

func TestNeverClosesAMergedGitHubPullOrDeletesAMovedBranch(t *testing.T) {
	p := githubPublication(t)
	pull := must(p.publish(p.input(nil), nil))
	p.pulls[0].state, p.pulls[0].merged = "closed", true
	p.reset()
	_, err := p.connector.ClosePull(context.Background(), p.connection, credential, pull, nil)
	expectCode(t, err, domain.Conflict)
	if len(p.writes()) != 0 {
		t.Fatalf("writes %v", methodsAndPaths(p.writes()))
	}

	p = githubPublication(t)
	first := must(p.publish(p.input(nil), nil))
	moved := must(p.publish(p.input(func(in *source.PublishInput) {
		revised("moved\n")(in)
		in.ExpectedHead, in.ExpectedPull = &first.HeadSHA, &first.RemoteID
	}), nil))
	p.reset()
	gone, err := p.connector.ClosePull(context.Background(), p.connection, credential, first, nil)
	if err != nil || gone {
		t.Fatalf("gone = %v, err = %v", gone, err)
	}
	if p.Ref("milo/task") != moved.HeadSHA || p.pulls[0].state != "closed" {
		t.Fatal("a branch that moved past the closed head was deleted")
	}
}
