package services

import (
	"context"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The adapters below present one feature's service or rules as the port another feature names for them. Each
// only translates the call; none adds a rule of its own.

// improvementDelivery is the delivery service as the improvement requests call it; they read the pull request
// the presentation recorded from the store, not from the answer.
type improvementDelivery struct{ delivery *deliveryhandler.Delivery }

var _ factoryloophandler.ImprovementDelivery = improvementDelivery{}

func (d improvementDelivery) PublishImprovement(ctx context.Context, actor *cstore.User, projectID, runID string) error {
	_, err := d.delivery.PublishImprovement(ctx, actor, projectID, runID)
	return err
}

func (d improvementDelivery) EndsWithBatch(ctx context.Context, receipt *cstore.Operation) (bool, error) {
	return d.delivery.EndsWithBatch(ctx, receipt)
}

// pullRefresher is the delivery service's read of a pull request as the factory definitions call it.
type pullRefresher struct{ delivery *deliveryhandler.Delivery }

var _ profilehandler.PullRefresher = pullRefresher{}

func (d pullRefresher) Refresh(ctx context.Context, actor *cstore.User, projectID, pullID string) error {
	_, err := d.delivery.Refresh(ctx, actor, projectID, pullID)
	return err
}
