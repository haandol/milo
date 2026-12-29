// Package storetest gives a test a canonical table of its own on the local DynamoDB and a direct view of it: what
// another release or an outside hand left in the table, and what the store holds, without the store's
// transactions and record contract. It is imported by tests only.
package storetest

import (
	"cmp"
	"context"
	cryptorand "crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"net/url"
	"os"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"github.com/haandol/milo/server/internal/store/table"
)

// localEndpoint is the test DynamoDB bun run local:up starts, which keeps its tables in memory.
const localEndpoint = "http://127.0.0.1:8007"

// Document is an entity document, or one of its revisions, as the table holds it.
type Document struct {
	Kind      string `json:"kind"`
	ID        string `json:"id"`
	ProjectID string `json:"project_id"`
	Revision  int64  `json:"revision"`
	Body      string `json:"body"`
}

// Audit is an audit entry as the table holds it.
type Audit struct {
	Sequence  int64  `json:"sequence"`
	ProjectID string `json:"project_id"`
	ActorID   string `json:"actor_id"`
	Action    string `json:"action"`
	TargetID  string `json:"target_id"`
	At        int64  `json:"at"`
}

// Secret is a sealed credential as the table holds it.
type Secret struct {
	ID        string `json:"id"`
	ProjectID string `json:"project_id"`
	Sealed    string `json:"sealed"`
}

// Token is a session token as the table holds it: the hash of its value.
type Token struct {
	Hash      string `json:"hash"`
	UserID    string `json:"user_id"`
	ExpiresAt *int64 `json:"expires_at"`
}

// State is the table's records. Documents are in the order of kind and id, revisions of kind, id and revision,
// audit entries of sequence, and secrets and tokens of id and hash.
type State struct {
	Documents []Document
	Revisions []Document
	Audit     []Audit
	Secrets   []Secret
	Tokens    []Token
}

// Table is one test's canonical table.
type Table struct {
	t      testing.TB
	Client *dynamodb.Client
	Name   string
}

// databases is how many databases the tests' tables are spread over. DynamoDB Local serves one database one
// request at a time, and without -sharedDb keeps each access key's tables in a database of its own, which costs it
// threads until it stops: a few let tests run side by side without one for every table.
const databases = 8

var local struct {
	once   sync.Once
	client *dynamodb.Client
	// databases are the clients of the databases New creates tables in.
	databases [databases]*dynamodb.Client
	err       error
}

// Endpoint is the loopback test DynamoDB: MILO_TEST_DYNAMODB_ENDPOINT, or the one bun run local:up starts.
func Endpoint(t testing.TB) string {
	// Read so that go test's cache knows a pass by the server it was against (scripts/server-verify.mjs).
	_ = os.Getenv("MILO_TEST_DYNAMODB_IMAGE")
	value := os.Getenv("MILO_TEST_DYNAMODB_ENDPOINT")
	if value == "" {
		value = localEndpoint
	}
	parsed, err := url.Parse(value)
	if err != nil {
		t.Fatal(err)
	}
	if host := parsed.Hostname(); host != "127.0.0.1" && host != "localhost" && host != "::1" {
		t.Fatal("tests accept a loopback DynamoDB only")
	}
	return value
}

// New creates a table of the test's own and deletes it when the test ends. Without MILO_TEST_DYNAMODB_ENDPOINT a
// DynamoDB that cannot be reached skips the test.
func New(t testing.TB) *Table {
	t.Helper()
	x := Named(t)
	x.Client = local.databases[rand.Uint32()%databases]
	if err := table.Create(context.Background(), x.Client, x.Name); err != nil {
		t.Fatal(err)
	}
	return x
}

// Named names a table for the test without creating it, in the database that table.LocalClient reaches.
func Named(t testing.TB) *Table {
	t.Helper()
	endpoint := Endpoint(t)
	local.once.Do(func() {
		local.client = table.LocalClient(endpoint, "us-east-1")
		for i := range local.databases {
			local.databases[i] = dynamodb.New(local.client.Options(), func(o *dynamodb.Options) {
				o.Credentials = aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
					return aws.Credentials{AccessKeyID: "test" + strconv.Itoa(i), SecretAccessKey: "local", Source: "milo-test"}, nil
				})
			})
		}
		_, local.err = local.client.ListTables(context.Background(), &dynamodb.ListTablesInput{Limit: aws.Int32(1)})
	})
	if local.err != nil {
		if os.Getenv("MILO_TEST_DYNAMODB_ENDPOINT") == "" {
			t.Skip("the local DynamoDB is not running (bun run local:up)")
		}
		t.Fatal(local.err)
	}
	suffix := make([]byte, 16)
	_, _ = cryptorand.Read(suffix)
	x := &Table{t: t, Client: local.client, Name: "milo-test-" + hex.EncodeToString(suffix)}
	t.Cleanup(func() {
		_, _ = x.Client.DeleteTable(context.Background(), &dynamodb.DeleteTableInput{TableName: &x.Name})
	})
	return x
}

func (x *Table) check(err error) {
	x.t.Helper()
	if err != nil {
		x.t.Fatal(err)
	}
}

// Items are the table's items, in no order.
func (x *Table) Items() []table.Item {
	x.t.Helper()
	var items []table.Item
	pages := dynamodb.NewScanPaginator(x.Client, &dynamodb.ScanInput{TableName: &x.Name, ConsistentRead: aws.Bool(true)})
	for pages.HasMorePages() {
		page, err := pages.NextPage(context.Background())
		x.check(err)
		for _, value := range page.Items {
			items = append(items, value)
		}
	}
	return items
}

// Item is one item, nil when there is none.
func (x *Table) Item(key table.Key) table.Item {
	x.t.Helper()
	answer, err := x.Client.GetItem(context.Background(), &dynamodb.GetItemInput{
		TableName: &x.Name, Key: key.Attributes(), ConsistentRead: aws.Bool(true),
	})
	x.check(err)
	if len(answer.Item) == 0 {
		return nil
	}
	return answer.Item
}

// batch puts and deletes items, 25 a request as DynamoDB allows, several requests at once.
func (x *Table) batch(requests []types.WriteRequest) {
	x.t.Helper()
	var group sync.WaitGroup
	failures := make(chan error, len(requests)/25+1)
	slots := make(chan struct{}, 4)
	for part := range slices.Chunk(requests, 25) {
		slots <- struct{}{}
		group.Go(func() {
			defer func() { <-slots }()
			for left := map[string][]types.WriteRequest{x.Name: part}; len(left) > 0; {
				answer, err := x.Client.BatchWriteItem(context.Background(), &dynamodb.BatchWriteItemInput{RequestItems: left})
				if err != nil {
					failures <- err
					return
				}
				left = answer.UnprocessedItems
			}
		})
	}
	group.Wait()
	close(failures)
	x.check(<-failures)
}

// Replace makes the table hold these records and nothing else, as Seed writes them. It writes only what differs, so
// a test that starts again and again from similar states pays for the differences.
func (x *Table) Replace(state State) {
	x.t.Helper()
	wanted, sequence := x.items(state)
	var requests []types.WriteRequest
	for _, held := range x.Items() {
		item, ok := wanted[held.Key()]
		switch {
		case !ok:
			requests = append(requests, types.WriteRequest{DeleteRequest: &types.DeleteRequest{Key: held.Key().Attributes()}})
		case reflect.DeepEqual(item, held):
			delete(wanted, held.Key())
		}
	}
	for _, item := range wanted {
		requests = append(requests, types.WriteRequest{PutRequest: &types.PutRequest{Item: item}})
	}
	x.batch(requests)
	x.advance(sequence)
}

// Seed writes the records into the table. A document is also the revision it names, which must be its last, and
// revisions without a document are a removed one's. The fence follows the audit entries and advances, as a commit
// does.
func (x *Table) Seed(state State) {
	x.t.Helper()
	items, sequence := x.items(state)
	requests := make([]types.WriteRequest, 0, len(items))
	for _, item := range items {
		requests = append(requests, types.WriteRequest{PutRequest: &types.PutRequest{Item: item}})
	}
	x.batch(requests)
	x.advance(sequence)
}

// items are the state's records as the store keeps them, and the last audit entry's sequence.
func (x *Table) items(state State) (map[table.Key]table.Item, int64) {
	x.t.Helper()
	items := map[table.Key]table.Item{}
	put := func(key table.Key, attributes table.Item) {
		item := key.Attributes()
		for name, value := range attributes {
			item[name] = value
		}
		items[key] = item
	}
	record := func(d Document) table.Item {
		return table.Item{table.Project: table.Text(d.ProjectID), table.Revision: table.Number(d.Revision), table.Body: table.Text(d.Body)}
	}
	last := map[[2]string]int64{}
	for _, d := range state.Revisions {
		put(table.RevisionKey(d.Kind, d.ID, d.Revision), record(d))
		last[[2]string{d.Kind, d.ID}] = max(last[[2]string{d.Kind, d.ID}], d.Revision)
	}
	current := map[[2]string]bool{}
	for _, d := range state.Documents {
		if d.Revision < last[[2]string{d.Kind, d.ID}] {
			x.t.Fatalf("the document %s %s is at revision %d, not its last", d.Kind, d.ID, d.Revision)
		}
		put(table.RevisionKey(d.Kind, d.ID, d.Revision), record(d))
		put(table.DocumentKey(d.Kind, d.ProjectID, d.ID), record(d))
		current[[2]string{d.Kind, d.ID}] = true
	}
	for _, d := range state.Revisions {
		if id := [2]string{d.Kind, d.ID}; !current[id] && d.Revision == last[id] {
			// Revisions without a document are a removed document's.
			items[table.RevisionKey(d.Kind, d.ID, d.Revision)][table.Removed] = &types.AttributeValueMemberBOOL{Value: true}
		}
	}
	sequence := int64(0)
	for _, a := range state.Audit {
		put(table.AuditKey(a.ProjectID, a.Sequence), table.Item{
			table.Sequence: table.Number(a.Sequence), table.Actor: table.Text(a.ActorID), table.Action: table.Text(a.Action),
			table.Target: table.Text(a.TargetID), table.At: table.Number(a.At),
		})
		sequence = max(sequence, a.Sequence)
	}
	for _, s := range state.Secrets {
		put(table.SecretOwnerKey(s.ID), table.Item{table.Project: table.Text(s.ProjectID)})
		put(table.SecretKey(s.ProjectID, s.ID), table.Item{table.Sealed: table.Text(s.Sealed)})
	}
	for _, token := range state.Tokens {
		session := table.Item{table.User: table.Text(token.UserID)}
		if token.ExpiresAt != nil {
			session[table.ExpiresAt] = table.Number(*token.ExpiresAt)
		}
		put(table.TokenKey(token.Hash), session)
	}
	return items, sequence
}

// last is a document's last revision in the table, nil when it has none.
func (x *Table) last(kind, id string) table.Item {
	x.t.Helper()
	answer, err := x.Client.Query(context.Background(), &dynamodb.QueryInput{
		TableName: &x.Name, ConsistentRead: aws.Bool(true), ScanIndexForward: aws.Bool(false), Limit: aws.Int32(1),
		KeyConditionExpression:    aws.String(table.PartitionKey + "=:pk"),
		ExpressionAttributeValues: table.Item{":pk": table.Text(table.RevisionPartition(kind, id))},
	})
	x.check(err)
	if len(answer.Items) == 0 {
		return nil
	}
	return answer.Items[0]
}

// Write puts documents over what the table holds, as another writer did: new ones, and the present ones at their
// last revision or a later one.
func (x *Table) Write(documents ...Document) {
	x.t.Helper()
	for _, d := range documents {
		if held := x.last(d.Kind, d.ID).Number(table.Revision); held > d.Revision {
			x.t.Fatalf("the document %s %s is written at revision %d over %d", d.Kind, d.ID, d.Revision, held)
		}
	}
	x.Seed(State{Documents: documents})
}

// WriteHistory adds revisions of documents the table holds, before their last one.
func (x *Table) WriteHistory(revisions ...Document) {
	x.t.Helper()
	var requests []types.WriteRequest
	for _, d := range revisions {
		if d.Revision >= x.last(d.Kind, d.ID).Number(table.Revision) {
			continue
		}
		item := table.RevisionKey(d.Kind, d.ID, d.Revision).Attributes()
		item[table.Project], item[table.Revision], item[table.Body] = table.Text(d.ProjectID), table.Number(d.Revision), table.Text(d.Body)
		requests = append(requests, types.WriteRequest{PutRequest: &types.PutRequest{Item: item}})
	}
	x.batch(requests)
}

// advance moves the fence as a commit whose last audit entry is sequence does.
func (x *Table) advance(sequence int64) {
	x.t.Helper()
	fence := x.Item(table.FenceKey)
	next := table.FenceKey.Attributes()
	for name, value := range fence {
		next[name] = value
	}
	next[table.Epoch] = table.Number(fence.Number(table.Epoch) + 1)
	next[table.Sequence] = table.Number(max(fence.Number(table.Sequence), sequence))
	_, err := x.Client.PutItem(context.Background(), &dynamodb.PutItemInput{TableName: &x.Name, Item: next})
	x.check(err)
}

// Advance moves the fence as another writer's commit does.
func (x *Table) Advance() {
	x.t.Helper()
	x.advance(0)
}

// Remove deletes a document and keeps its revisions, as the store removes a membership.
func (x *Table) Remove(kind, id string) {
	x.t.Helper()
	for _, d := range x.State().Documents {
		if d.Kind != kind || d.ID != id {
			continue
		}
		key := table.RevisionKey(kind, id, d.Revision)
		revision := x.Item(key)
		revision[table.Removed] = &types.AttributeValueMemberBOOL{Value: true}
		x.batch([]types.WriteRequest{
			{PutRequest: &types.PutRequest{Item: revision}},
			{DeleteRequest: &types.DeleteRequest{Key: table.DocumentKey(kind, d.ProjectID, id).Attributes()}},
		})
	}
	x.advance(0)
}

// RemoveSecrets deletes every credential.
func (x *Table) RemoveSecrets() {
	x.t.Helper()
	var requests []types.WriteRequest
	for _, s := range x.State().Secrets {
		for _, key := range []table.Key{table.SecretOwnerKey(s.ID), table.SecretKey(s.ProjectID, s.ID)} {
			requests = append(requests, types.WriteRequest{DeleteRequest: &types.DeleteRequest{Key: key.Attributes()}})
		}
	}
	x.batch(requests)
	x.advance(0)
}

// State reads every record.
func (x *Table) State() State {
	x.t.Helper()
	var state State
	for _, item := range x.Items() {
		key := item.Key()
		family, rest, _ := strings.Cut(key.Partition, "#")
		switch family {
		case "doc":
			state.Documents = append(state.Documents, Document{Kind: rest, ID: table.DocumentID(item),
				ProjectID: item.Text(table.Project), Revision: item.Number(table.Revision), Body: item.Text(table.Body)})
		case "rev":
			kind, id, _ := strings.Cut(rest, "#")
			state.Revisions = append(state.Revisions, Document{Kind: kind, ID: id,
				ProjectID: item.Text(table.Project), Revision: item.Number(table.Revision), Body: item.Text(table.Body)})
		case "audit":
			state.Audit = append(state.Audit, Audit{Sequence: item.Number(table.Sequence), ProjectID: rest,
				ActorID: item.Text(table.Actor), Action: item.Text(table.Action), TargetID: item.Text(table.Target), At: item.Number(table.At)})
		case "secrets":
			state.Secrets = append(state.Secrets, Secret{ID: key.Sort, ProjectID: rest, Sealed: item.Text(table.Sealed)})
		case "token":
			token := Token{Hash: rest, UserID: item.Text(table.User)}
			if item.Has(table.ExpiresAt) {
				expires := item.Number(table.ExpiresAt)
				token.ExpiresAt = &expires
			}
			state.Tokens = append(state.Tokens, token)
		}
	}
	for _, documents := range [][]Document{state.Documents, state.Revisions} {
		slices.SortFunc(documents, func(a, b Document) int {
			return cmp.Or(cmp.Compare(a.Kind, b.Kind), cmp.Compare(a.ID, b.ID), cmp.Compare(a.Revision, b.Revision))
		})
	}
	slices.SortFunc(state.Audit, func(a, b Audit) int { return cmp.Compare(a.Sequence, b.Sequence) })
	slices.SortFunc(state.Secrets, func(a, b Secret) int { return cmp.Compare(a.ID, b.ID) })
	slices.SortFunc(state.Tokens, func(a, b Token) int { return cmp.Compare(a.Hash, b.Hash) })
	return state
}

// Everything is every record as text, to compare a state before and after a refused request.
func (x *Table) Everything() string {
	x.t.Helper()
	return Text(x.State())
}

// Text is records as JSON text.
func Text(records any) string {
	encoded, err := json.Marshal(records)
	if err != nil {
		panic(fmt.Sprintf("storetest: %v", err))
	}
	return string(encoded)
}

// Of are the documents of a kind.
func Of(documents []Document, kind string) []Document {
	return slices.DeleteFunc(slices.Clone(documents), func(d Document) bool { return d.Kind != kind })
}

// In are the documents of a project.
func In(documents []Document, projectID string) []Document {
	return slices.DeleteFunc(slices.Clone(documents), func(d Document) bool { return d.ProjectID != projectID })
}
