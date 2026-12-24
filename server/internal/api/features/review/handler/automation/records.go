package automation

import (
	"context"
	"errors"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	deliveryrecords "github.com/haandol/milo/server/internal/api/features/delivery/records"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The records tier processing reads and writes: the contract value the rules read and the JSON object in the
// stored key order a write starts from, so a record keeps the key order the TypeScript server gives it (an
// existing key keeps its place, a new one is appended).
type (
	Pull      = deliveryhandler.Pull
	Run       = deliveryhandler.Run
	Operation = deliveryhandler.Operation
	Policy    = deliveryhandler.Record[cstore.Policy]
	Example   = deliveryhandler.Record[cstore.Example]
	Project   = deliveryhandler.Record[cstore.Project]
)

func fail(code domain.Code) error { return domain.NewError(code) }

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// codeOf is the public code of a failure, "" for one that is no domain error.
func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// hash is the TypeScript server's hash of a string or a JSON value (see platform.Hash).
func hash(value any) string { return platform.Hash(value) }

// get is the contract value of a stored record, nil when there is none.
func get[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*T, error) {
	record, err := deliveryrecords.Get[T](ctx, c, kind, id)
	if err != nil || record == nil {
		return nil, err
	}
	return record.Value, nil
}

// listRecords are the project's records of kind (every project's for an empty projectID), in the store's order.
func listRecords[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID string) ([]*deliveryhandler.Record[T], error) {
	if projectID == "" {
		return deliveryrecords.List[T](ctx, c, kind, nil)
	}
	return deliveryrecords.List[T](ctx, c, kind, &projectID)
}

// listValues are the contract values of listRecords.
func listValues[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID string) ([]*T, error) {
	if projectID == "" {
		return deliveryrecords.ListValues[T](ctx, c, kind, nil)
	}
	return deliveryrecords.ListValues[T](ctx, c, kind, &projectID)
}

// spread is `{ ...object, ...changes }`: a copy of object with every member of changes set in changes' order
// (an existing key keeps its place, a new one is appended).
func spread(object, changes *jsjson.Object) *jsjson.Object {
	next := object.Clone()
	if changes == nil {
		return next
	}
	for _, key := range changes.Keys() {
		value, _ := changes.Get(key)
		next.Set(key, value)
	}
	return next
}

// orNull is `value ?? null`.
func orNull(value any) any {
	if deliveryrecords.Nullish(value) {
		return nil
	}
	return value
}

// same reports whether two JSON values have the same JSON.stringify text.
func same(a, b any) bool { return string(jsjson.MustStringify(a)) == string(jsjson.MustStringify(b)) }

// sortedUnique is `[...new Set(list)].sort()`: JavaScript's default sort compares UTF-16 code units.
func sortedUnique(list []string) []string {
	result := deliveryrecords.Unique(list)
	js.SortUTF16(result)
	return result
}

// nullText is a nullable text as a JSON value: nil for null.
func nullText(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// credential is the project's source credential as the source port takes it.
func (a *Automation) credential(ctx context.Context, project *cstore.Project) (sourceport.Credential, error) {
	credential, err := a.ctx.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return sourceport.Credential{}, err
	}
	return platform.SourceCredential(credential), nil
}

// target is the project's connection as the source port reads a pull request through it.
func target(project *cstore.Project) sourceport.Target {
	return sourceport.Target{SourceConnection: project.Connection}
}

// approvalObject is an approval count as core's countApprovals writes it: headSha, required, approvers,
// eligible, unattributed, reasons, and soloOperation only while the project's solo operation is on.
func approvalObject(count *cstore.ApprovalCount) *jsjson.Object {
	if count == nil {
		return nil
	}
	object := jsjson.Obj("headSha", count.HeadSHA, "required", count.Required, "approvers", deliveryrecords.StringValues(count.Approvers),
		"eligible", deliveryrecords.StringValues(count.Eligible), "unattributed", deliveryrecords.StringValues(count.Unattributed),
		"reasons", deliveryrecords.StringValues(count.Reasons))
	if solo := count.SoloOperation; solo != nil {
		object.Set("soloOperation", jsjson.Obj("applies", solo.Applies, "reason", solo.Reason))
	}
	return object
}
