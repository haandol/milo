package store

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"github.com/haandol/milo/server/internal/store/table"
)

const (
	// One DynamoDB transaction holds 100 actions and 4 MB. A chunk of writes leaves one action for the fence and
	// room for what the size estimate does not count.
	chunkWrites = 99
	chunkBytes  = 3 << 20
	// applyAttempts bounds how often one chunk of a decided commit is tried against other appliers of the same.
	applyAttempts = 8
)

// fence is the installation's one record every commit is conditioned on.
type fence struct {
	exists bool
	// epoch counts the commits.
	epoch int64
	// sequence is the last audit entry's number.
	sequence int64
	// pending is the decided commit whose writes may not all be applied yet, empty for none, and parts how many
	// writes it has.
	pending string
	parts   int64
}

func (s *Store) readFence(ctx context.Context) (fence, error) {
	answer, err := s.client.GetItem(ctx, &dynamodb.GetItemInput{
		TableName: s.table, Key: table.FenceKey.Attributes(), ConsistentRead: aws.Bool(true),
	})
	if err != nil {
		return fence{}, err
	}
	value := item(answer.Item)
	return fence{
		exists: len(value) > 0, epoch: value.Number(table.Epoch), sequence: value.Number(table.Sequence),
		pending: value.Text(table.Pending), parts: value.Number(table.Parts),
	}, nil
}

// settledFence reads the fence, first finishing a decided commit another process left unapplied.
func (s *Store) settledFence(ctx context.Context) (fence, error) {
	for {
		current, err := s.readFence(ctx)
		if err != nil || current.pending == "" {
			return current, err
		}
		if err := s.apply(ctx, current.pending, current.parts); err != nil {
			return fence{}, err
		}
	}
}

// moved reports whether another commit was decided since the fence was read.
func (s *Store) moved(ctx context.Context, began fence) (bool, error) {
	current, err := s.readFence(ctx)
	return err == nil && current.epoch != began.epoch, err
}

// advance is the fence's update that decides a commit: it holds only while the epoch is still the one the
// transaction began on. pending names the commit when its writes are applied after it.
func (s *Store) advance(began fence, sequence int64, pending string, parts int) *types.Update {
	update := &types.Update{
		TableName:                s.table,
		Key:                      table.FenceKey.Attributes(),
		UpdateExpression:         aws.String("SET #epoch=:next, #sequence=:sequence"),
		ConditionExpression:      aws.String("#epoch=:epoch AND attribute_not_exists(#pending)"),
		ExpressionAttributeNames: map[string]string{"#epoch": table.Epoch, "#sequence": table.Sequence, "#pending": table.Pending},
		ExpressionAttributeValues: item{
			":next": table.Number(began.epoch + 1), ":sequence": table.Number(sequence), ":epoch": table.Number(began.epoch),
		},
	}
	if !began.exists {
		update.ConditionExpression = aws.String("attribute_not_exists(#epoch) AND attribute_not_exists(#pending)")
		delete(update.ExpressionAttributeValues, ":epoch")
	}
	if pending != "" {
		update.UpdateExpression = aws.String(*update.UpdateExpression + ", #pending=:pending, #parts=:parts")
		update.ExpressionAttributeNames["#parts"] = table.Parts
		update.ExpressionAttributeValues[":pending"] = table.Text(pending)
		update.ExpressionAttributeValues[":parts"] = table.Number(int64(parts))
	}
	return update
}

// commit applies all the writes, or none when another commit was decided since the transaction began.
func (s *Store) commit(ctx context.Context, began fence, writes []write, sequence int64) error {
	parts := chunks(writes)
	if len(parts) > 1 {
		return s.commitLarge(ctx, began, writes, sequence)
	}
	// The SDK sends one idempotency token with every retry of the request, so a retry after a lost answer is
	// answered as the first was and never applies or refuses the writes a second time.
	return s.transactWrite(ctx, types.TransactWriteItem{Update: s.advance(began, sequence, "", 0)}, parts[0])
}

// transactWrite applies the writes in one DynamoDB transaction with a condition on the fence; a refused condition
// is errFenceMoved.
func (s *Store) transactWrite(ctx context.Context, condition types.TransactWriteItem, writes []write) error {
	actions := make([]types.TransactWriteItem, 0, len(writes)+1)
	actions = append(actions, condition)
	for _, w := range writes {
		actions = append(actions, w.action(s.table))
	}
	_, err := s.client.TransactWriteItems(ctx, &dynamodb.TransactWriteItemsInput{TransactItems: actions})
	if canceledFor(err, "ConditionalCheckFailed") {
		return errFenceMoved
	}
	return err
}

// chunks divides writes into parts one DynamoDB transaction holds beside its condition.
func chunks(writes []write) [][]write {
	var parts [][]write
	start, size := 0, 0
	for i, w := range writes {
		bytes := w.size()
		if i > start && (i-start == chunkWrites || size+bytes > chunkBytes) {
			parts = append(parts, writes[start:i])
			start, size = i, 0
		}
		size += bytes
	}
	return append(parts, writes[start:])
}

// commitLarge commits more writes than one DynamoDB transaction holds. It records them as the journal of a
// commit, decides that commit with one conditional write of the fence, and then applies it. Until the decision
// nobody reads the journal; after it, whoever begins a transaction finishes applying it first.
func (s *Store) commitLarge(ctx context.Context, began fence, writes []write, sequence int64) error {
	name := make([]byte, 16)
	if _, err := rand.Read(name); err != nil {
		return err
	}
	commit := hex.EncodeToString(name)
	journal := make([]write, len(writes))
	for i, w := range writes {
		k := table.JournalKey(commit, i)
		value := k.Attributes()
		if w.value == nil {
			value[table.Wrapped] = &types.AttributeValueMemberM{Value: w.key.Attributes()}
			value[table.Removed] = &types.AttributeValueMemberBOOL{Value: true}
		} else {
			value[table.Wrapped] = &types.AttributeValueMemberM{Value: w.value}
		}
		journal[i] = write{k, value}
	}
	for _, part := range chunks(journal) {
		unmoved := types.TransactWriteItem{ConditionCheck: s.unmoved(began)}
		if err := s.transactWrite(ctx, unmoved, part); err != nil {
			s.discard(ctx, journal)
			return err
		}
	}
	// The decision is a transaction of one write for its idempotency token: a retry after a lost answer is not
	// refused by its own success.
	decision := types.TransactWriteItem{Update: s.advance(began, sequence, commit, len(writes))}
	if err := s.transactWrite(ctx, decision, nil); err != nil {
		if lostToAnother(err) {
			s.discard(ctx, journal)
		}
		// After any other failure the decision may have been made: the journal stays for whoever finds it pending.
		return err
	}
	// The commit is decided. What is not applied now, for a failure or a stop, the next transaction applies before
	// it reads anything; that is not a failure of this commit.
	_ = s.apply(context.WithoutCancel(ctx), commit, int64(len(writes)))
	return nil
}

// unmoved is the condition that the epoch is still the one the transaction began on.
func (s *Store) unmoved(began fence) *types.ConditionCheck {
	check := &types.ConditionCheck{
		TableName: s.table, Key: table.FenceKey.Attributes(),
		ConditionExpression:      aws.String("attribute_not_exists(#epoch)"),
		ExpressionAttributeNames: map[string]string{"#epoch": table.Epoch},
	}
	if began.exists {
		check.ConditionExpression = aws.String("#epoch=:epoch")
		check.ExpressionAttributeValues = item{":epoch": table.Number(began.epoch)}
	}
	return check
}

// errIncompleteCommit is a decided commit whose recorded writes are missing: the table lost records.
var errIncompleteCommit = errors.New("store: a pending commit is incomplete")

// apply applies the decided commit's writes, clears it from the fence and deletes its journal. Several processes
// may do it at once: the writes are the same, and none is applied once the commit is cleared.
func (s *Store) apply(ctx context.Context, commit string, count int64) error {
	recorded, err := s.stored(ctx, selection{partition: table.JournalPartition(commit)}, nil)
	if err != nil {
		return err
	}
	if int64(len(recorded)) != count {
		current, err := s.readFence(ctx)
		if err == nil && current.pending == commit {
			err = errIncompleteCommit
		}
		return err
	}
	writes, journal := make([]write, len(recorded)), make([]write, len(recorded))
	for i, part := range recorded {
		wrapped, _ := part[table.Wrapped].(*types.AttributeValueMemberM)
		if wrapped == nil {
			return errIncompleteCommit
		}
		value := item(wrapped.Value)
		writes[i] = write{key: value.Key(), value: value}
		if part.Has(table.Removed) {
			writes[i].value = nil
		}
		journal[i] = write{key: part.Key()}
	}
	pending := types.ConditionCheck{
		TableName: s.table, Key: table.FenceKey.Attributes(),
		ConditionExpression:       aws.String("#pending=:pending"),
		ExpressionAttributeNames:  map[string]string{"#pending": table.Pending},
		ExpressionAttributeValues: item{":pending": table.Text(commit)},
	}
	for _, part := range chunks(writes) {
		err := s.applying(ctx, func() error {
			return s.transactWrite(ctx, types.TransactWriteItem{ConditionCheck: &pending}, part)
		})
		if errors.Is(err, errFenceMoved) {
			return nil // another process finished it
		}
		if err != nil {
			return err
		}
	}
	err = s.applying(ctx, func() error {
		_, err := s.client.UpdateItem(ctx, &dynamodb.UpdateItemInput{
			TableName: s.table, Key: table.FenceKey.Attributes(),
			UpdateExpression:          aws.String("REMOVE #pending, #parts"),
			ConditionExpression:       pending.ConditionExpression,
			ExpressionAttributeNames:  map[string]string{"#pending": table.Pending, "#parts": table.Parts},
			ExpressionAttributeValues: pending.ExpressionAttributeValues,
		})
		return err
	})
	var cleared *types.ConditionalCheckFailedException
	if err != nil && !errors.As(err, &cleared) {
		return err
	}
	s.discard(ctx, journal)
	return nil
}

// applying tries one step of a decided commit again while others applying the same commit are in its way.
func (s *Store) applying(ctx context.Context, step func() error) error {
	for attempt := 0; ; attempt++ {
		err := step()
		if err == nil || errors.Is(err, errFenceMoved) || !lostToAnother(err) || attempt+1 == applyAttempts {
			return err
		}
		if err := s.wait(ctx, retryWait(attempt, s.jitter)); err != nil {
			return err
		}
	}
}

// discard deletes a journal nobody needs. What a failure leaves is never read again.
func (s *Store) discard(ctx context.Context, journal []write) {
	ctx = context.WithoutCancel(ctx)
	removals := make([]write, len(journal))
	for i, w := range journal {
		removals[i] = write{key: w.key}
	}
	for _, part := range chunks(removals) {
		actions := make([]types.TransactWriteItem, len(part))
		for i, w := range part {
			actions[i] = w.action(s.table)
		}
		if _, err := s.client.TransactWriteItems(ctx, &dynamodb.TransactWriteItemsInput{TransactItems: actions}); err != nil {
			return
		}
	}
}
