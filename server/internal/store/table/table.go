// Package table is the layout of the canonical DynamoDB table: its keys, the items the store keeps in it and how
// their values are written. The store (package store) and the tests' direct view of the table (package storetest)
// share it.
package table

import (
	"context"
	"errors"
	"fmt"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"github.com/haandol/milo/server/internal/domain"
)

// The table's keys. The installation creates the table with them (packages/infra) and Create does locally;
// they are the same in every release.
const (
	PartitionKey = "pk"
	SortKey      = "sk"

	maxPartitionKeyBytes = 2048
	maxSortKeyBytes      = 1024
)

// The attributes of the store's items beside the keys.
const (
	Project    = "project"
	Revision   = "revision"
	Body       = "body"
	Removed    = "removed"
	Actor      = "actor"
	Action     = "action"
	Target     = "target"
	At         = "at"
	Sealed     = "sealed"
	User       = "user"
	ExpiresAt  = "expiresAt"
	Owner      = "owner"
	Generation = "generation"
	Epoch      = "epoch"
	Sequence   = "sequence"
	Pending    = "pending"
	Parts      = "parts"
	Wrapped    = "item"
)

// Item is one item of the table, its keys included.
type Item map[string]types.AttributeValue

// Key names one item.
type Key struct{ Partition, Sort string }

// The items the store keeps:
//
//	doc#<kind>            <project>#<id>   an entity document's current revision, listed by project
//	rev#<kind>#<id>       <revision>       each revision of a document; the last one is its current body
//	audit#<project>       <sequence>       an audit entry
//	secrets#<project>     <id>             a sealed credential
//	secretowner#<id>      secretowner      the project a credential belongs to
//	token#<hash>          token            a session token
//	lease#<name>          lease            a controller lease
//	fence                 fence            the installation's epoch, audit sequence and pending commit
//	journal#<commit>      <part>           the writes of a pending commit
//
// Numbers in sort keys are zero-padded (Ordered), so their byte order is their order.

func DocumentPartition(kind string) string { return "doc#" + kind }
func DocumentKey(kind, project, id string) Key {
	return Key{DocumentPartition(kind), project + "#" + id}
}

// DocumentID is the id of a document listed by project: its sort key after its project.
func DocumentID(document Item) string {
	return strings.TrimPrefix(document.Text(SortKey), document.Text(Project)+"#")
}

func RevisionKey(kind, id string, revision int64) Key {
	return Key{RevisionPartition(kind, id), Ordered(revision)}
}
func RevisionPartition(kind, id string) string { return "rev#" + kind + "#" + id }
func AuditKey(project string, sequence int64) Key {
	return Key{AuditPartition(project), Ordered(sequence)}
}
func AuditPartition(project string) string   { return "audit#" + project }
func SecretKey(project, id string) Key       { return Key{SecretsPartition(project), id} }
func SecretsPartition(project string) string { return "secrets#" + project }
func SecretOwnerKey(id string) Key           { return Key{"secretowner#" + id, "secretowner"} }
func TokenKey(hash string) Key               { return Key{"token#" + hash, "token"} }
func LeaseKey(name string) Key               { return Key{"lease#" + name, "lease"} }
func JournalKey(commit string, part int) Key {
	return Key{JournalPartition(commit), Ordered(int64(part))}
}
func JournalPartition(commit string) string { return "journal#" + commit }

var FenceKey = Key{"fence", "fence"}

func Ordered(number int64) string { return fmt.Sprintf("%019d", number) }

func Text(value string) types.AttributeValue { return &types.AttributeValueMemberS{Value: value} }
func Number(value int64) types.AttributeValue {
	return &types.AttributeValueMemberN{Value: strconv.FormatInt(value, 10)}
}

func (k Key) Attributes() Item {
	return Item{PartitionKey: Text(k.Partition), SortKey: Text(k.Sort)}
}

func (i Item) Key() Key { return Key{i.Text(PartitionKey), i.Text(SortKey)} }

// Text is the item's string attribute, empty when it has none.
func (i Item) Text(name string) string {
	value, _ := i[name].(*types.AttributeValueMemberS)
	if value == nil {
		return ""
	}
	return value.Value
}

// Number is the item's integer attribute, 0 when it has none.
func (i Item) Number(name string) int64 {
	value, _ := i[name].(*types.AttributeValueMemberN)
	if value == nil {
		return 0
	}
	parsed, _ := strconv.ParseInt(value.Value, 10, 64)
	return parsed
}

func (i Item) Has(name string) bool { _, ok := i[name]; return ok }

// Size estimates the bytes DynamoDB counts for an item: its attribute names and values.
func (i Item) Size() int {
	total := 0
	for name, value := range i {
		total += len(name) + valueSize(value)
	}
	return total
}

func valueSize(value types.AttributeValue) int {
	switch v := value.(type) {
	case *types.AttributeValueMemberS:
		return len(v.Value)
	case *types.AttributeValueMemberN:
		return len(v.Value) + 1
	case *types.AttributeValueMemberM:
		return Item(v.Value).Size() + 3 + len(v.Value)
	default:
		return 1
	}
}

// Valid refuses keys DynamoDB refuses, before anything is written with them: a write already decided in a
// pending commit must be one the table accepts.
func (k Key) Valid() error {
	if k.Partition == "" || k.Sort == "" || len(k.Partition) > maxPartitionKeyBytes || len(k.Sort) > maxSortKeyBytes ||
		!utf8.ValidString(k.Partition) || !utf8.ValidString(k.Sort) {
		return domain.NewError(domain.InvalidInput)
	}
	return nil
}

// Create creates the canonical table when it is missing and waits until it is active, for local stores and
// tests; the installation's stack creates the production table with the same keys.
func Create(ctx context.Context, client *dynamodb.Client, table string) error {
	_, err := client.CreateTable(ctx, &dynamodb.CreateTableInput{
		TableName:   aws.String(table),
		BillingMode: types.BillingModePayPerRequest,
		AttributeDefinitions: []types.AttributeDefinition{
			{AttributeName: aws.String(PartitionKey), AttributeType: types.ScalarAttributeTypeS},
			{AttributeName: aws.String(SortKey), AttributeType: types.ScalarAttributeTypeS},
		},
		KeySchema: []types.KeySchemaElement{
			{AttributeName: aws.String(PartitionKey), KeyType: types.KeyTypeHash},
			{AttributeName: aws.String(SortKey), KeyType: types.KeyTypeRange},
		},
	})
	var exists *types.ResourceInUseException
	if err != nil && !errors.As(err, &exists) {
		return err
	}
	return dynamodb.NewTableExistsWaiter(client, func(o *dynamodb.TableExistsWaiterOptions) {
		o.MinDelay = 50 * time.Millisecond
	}).Wait(ctx, &dynamodb.DescribeTableInput{TableName: aws.String(table)}, time.Minute)
}

// LocalClient reaches a DynamoDB on the developer's machine (DynamoDB Local), which accepts any credentials.
func LocalClient(endpoint, region string) *dynamodb.Client {
	return dynamodb.New(dynamodb.Options{
		BaseEndpoint: aws.String(endpoint),
		Region:       region,
		Credentials: aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
			return aws.Credentials{AccessKeyID: "local", SecretAccessKey: "local", Source: "milo-local"}, nil
		}),
	})
}
