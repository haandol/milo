package projectshandler

import (
	"context"
	"encoding/json"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

func operationsOf(ctx context.Context, c *platform.Context, recordID string) (factory.EffectiveOperations, error) {
	raw, err := c.Store.Get(ctx, "factoryDefinitions", recordID)
	if err != nil {
		return factory.EffectiveOperations{}, err
	}
	return effectiveOf(c, raw)
}

// effectiveOf are the operational settings of a stored definition record (nil for none).
func effectiveOf(c *platform.Context, raw json.RawMessage) (factory.EffectiveOperations, error) {
	var operations *cstore.FactoryOperations
	if raw != nil {
		record, err := decode[cstore.FactoryDefinitionRecord]("factoryDefinitions", raw)
		if err != nil {
			return factory.EffectiveOperations{}, err
		}
		if value, ok := record.Operations.Get(); ok {
			operations = &value
		}
	}
	return factory.Effective(operations, float64(c.Concurrency)), nil
}

// ProjectOperations are a project's operational settings as applied now: the values its factory definition
// last applied, or the installation defaults, always within the installation's concurrency.
func ProjectOperations(ctx context.Context, c *platform.Context, projectID string) (factory.EffectiveOperations, error) {
	return operationsOf(ctx, c, profilehandler.FactoryDefinitionRecordID(projectID))
}

// ProjectsOperations are ProjectOperations of each of the projects, by project, read at once.
func ProjectsOperations(ctx context.Context, c *platform.Context, projectIDs []string) (map[string]factory.EffectiveOperations, error) {
	ids := make([]string, len(projectIDs))
	for i, projectID := range projectIDs {
		ids[i] = profilehandler.FactoryDefinitionRecordID(projectID)
	}
	raws, err := c.Store.GetMany(ctx, "factoryDefinitions", ids)
	if err != nil {
		return nil, err
	}
	out := make(map[string]factory.EffectiveOperations, len(projectIDs))
	for i, projectID := range projectIDs {
		if out[projectID], err = effectiveOf(c, raws[ids[i]]); err != nil {
			return nil, err
		}
	}
	return out, nil
}

// FactoryLoopOperations are the factory loop's operational settings: the Codex time limits its definition last
// applied, or the installation defaults. It takes no polling or concurrency setting of its own.
func FactoryLoopOperations(ctx context.Context, c *platform.Context, projectID string) (factory.EffectiveOperations, error) {
	return operationsOf(ctx, c, profilehandler.FactoryLoopRecordID(projectID))
}
