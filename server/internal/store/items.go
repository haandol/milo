package store

import (
	"context"
	"slices"
	"strings"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/table"
)

// last sorts after every character a sort key holds.
const last = "\U0010FFFF"

// selection is a range of one partition's items in sort key order. Every read is strongly consistent, and inside
// a transaction it also shows the transaction's own writes.
type selection struct {
	partition string
	// prefix and after select the sort keys that begin with prefix and are greater than prefix+after.
	prefix, after string
	descending    bool
	// limit is the most items returned; 0 returns all.
	limit int
	// keep, when set, drops the items it refuses.
	keep func(item) bool
}

func (q selection) low() string { return q.prefix + q.after }

// covers reports whether the range holds the sort key.
func (q selection) covers(sort string) bool {
	return strings.HasPrefix(sort, q.prefix) && (q.after == "" || sort > q.low())
}

// get reads one item; nil when there is none.
func (s *Store) get(ctx context.Context, k key) (item, error) {
	state, err := s.transactionOf(ctx)
	if err != nil {
		return nil, err
	}
	if state != nil {
		if written, ok := state.written(k); ok {
			return written, nil
		}
	}
	if k.Valid() != nil {
		return nil, nil
	}
	answer, err := s.client.GetItem(ctx, &dynamodb.GetItemInput{
		TableName: s.table, Key: k.Attributes(), ConsistentRead: aws.Bool(true),
	})
	if err != nil {
		return nil, err
	}
	if len(answer.Item) == 0 {
		return nil, nil
	}
	return answer.Item, nil
}

// query reads the selection.
func (s *Store) query(ctx context.Context, q selection) ([]item, error) {
	state, err := s.transactionOf(ctx)
	if err != nil {
		return nil, err
	}
	var written map[string]item
	if state != nil {
		written = state.writtenIn(q)
	}
	if (key{Partition: q.partition, Sort: q.low() + last}).Valid() != nil {
		return nil, nil
	}
	found, err := s.stored(ctx, q, written)
	if err != nil || len(written) == 0 {
		return found, err
	}
	for _, value := range written {
		if value != nil && (q.keep == nil || q.keep(value)) {
			found = append(found, value)
		}
	}
	slices.SortFunc(found, func(a, b item) int {
		order := strings.Compare(a.Text(table.SortKey), b.Text(table.SortKey))
		if q.descending {
			return -order
		}
		return order
	})
	if q.limit > 0 && len(found) > q.limit {
		found = found[:q.limit]
	}
	return found, nil
}

// stored reads the selection from the table, without the items the transaction has written over.
func (s *Store) stored(ctx context.Context, q selection, written map[string]item) ([]item, error) {
	input := &dynamodb.QueryInput{
		TableName:                 s.table,
		ConsistentRead:            aws.Bool(true),
		ScanIndexForward:          aws.Bool(!q.descending),
		KeyConditionExpression:    aws.String(table.PartitionKey + "=:pk"),
		ExpressionAttributeValues: item{":pk": table.Text(q.partition)},
	}
	switch {
	case q.after != "":
		// The range includes low, which the loop below drops.
		input.KeyConditionExpression = aws.String(table.PartitionKey + "=:pk AND " + table.SortKey + " BETWEEN :low AND :high")
		input.ExpressionAttributeValues[":low"] = table.Text(q.low())
		input.ExpressionAttributeValues[":high"] = table.Text(q.prefix + last)
	case q.prefix != "":
		input.KeyConditionExpression = aws.String(table.PartitionKey + "=:pk AND begins_with(" + table.SortKey + ",:prefix)")
		input.ExpressionAttributeValues[":prefix"] = table.Text(q.prefix)
	}
	if q.limit > 0 {
		input.Limit = aws.Int32(int32(q.limit) + 1)
	}
	var found []item
	for {
		page, err := s.client.Query(ctx, input)
		if err != nil {
			return nil, err
		}
		for _, value := range page.Items {
			value := item(value)
			sort := value.Text(table.SortKey)
			if _, over := written[sort]; over || !q.covers(sort) || q.keep != nil && !q.keep(value) {
				continue
			}
			if found = append(found, value); q.limit > 0 && len(found) == q.limit {
				return found, nil
			}
		}
		if len(page.LastEvaluatedKey) == 0 {
			return found, nil
		}
		input.ExclusiveStartKey = page.LastEvaluatedKey
	}
}

// put writes an item in the transaction ctx carries.
func (s *Store) put(ctx context.Context, k key, attributes item) error {
	state, err := s.requireTransaction(ctx)
	if err != nil {
		return err
	}
	if err := k.Valid(); err != nil {
		return err
	}
	value := k.Attributes()
	for name, attribute := range attributes {
		value[name] = attribute
	}
	return state.write(k, value)
}

// remove deletes an item, present or not, in the transaction ctx carries.
func (s *Store) remove(ctx context.Context, k key) error {
	state, err := s.requireTransaction(ctx)
	if err != nil {
		return err
	}
	if err := k.Valid(); err != nil {
		return err
	}
	return state.write(k, nil)
}

// write is one item a transaction puts, or deletes when it has no value.
type write struct {
	key   key
	value item
}

func (w write) size() int {
	if w.value == nil {
		return len(w.key.Partition) + len(w.key.Sort)
	}
	return w.value.Size()
}

func (w write) action(name *string) types.TransactWriteItem {
	if w.value == nil {
		return types.TransactWriteItem{Delete: &types.Delete{TableName: name, Key: w.key.Attributes()}}
	}
	return types.TransactWriteItem{Put: &types.Put{TableName: name, Item: w.value}}
}

// written is the item the transaction left at k: nil for one it deleted. ok is false when it wrote none.
func (t *txState) written(k key) (item, bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	at, ok := t.index[k]
	if !ok {
		return nil, false
	}
	return t.writes[at].value, true
}

// writtenIn returns the transaction's writes in the selection's range by sort key, nil for a deleted item.
func (t *txState) writtenIn(q selection) map[string]item {
	t.mu.Lock()
	defer t.mu.Unlock()
	var found map[string]item
	for _, w := range t.writes {
		if w.key.Partition == q.partition && q.covers(w.key.Sort) {
			if found == nil {
				found = map[string]item{}
			}
			found[w.key.Sort] = w.value
		}
	}
	return found
}

// write records a write; a later one of the same item replaces it.
func (t *txState) write(k key, value item) error {
	t.mu.Lock()
	defer t.mu.Unlock()
	if !t.active.Load() {
		return fail(domain.InternalError)
	}
	if at, ok := t.index[k]; ok {
		t.writes[at].value = value
		return nil
	}
	t.index[k] = len(t.writes)
	t.writes = append(t.writes, write{k, value})
	return nil
}

// read is the last revision of the document's partition the transaction has read or written, so it reads each
// document once. ok is false when it has not.
func (t *txState) read(partition string) (item, bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	latest, ok := t.latest[partition]
	return latest, ok
}

func (t *txState) remember(partition string, latest item) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.latest[partition] = latest
}
