-- DW-M1-R1a-GENERIC-BROKER-CORE: additive generic Execution Broker core tables,
-- append-only Trajectory triggers, and SECURITY DEFINER Broker write ports.
-- Reuses existing schemas `execution` and `trajectory` only; no new schemas or role creation.
BEGIN;

CREATE TABLE IF NOT EXISTS execution.campaign_runs (
    run_id uuid PRIMARY KEY,
    engagement_id uuid NOT NULL,
    campaign_id uuid NOT NULL,
    execution_mode text NOT NULL CHECK (execution_mode IN ('fixture', 'lab', 'live')),
    status text NOT NULL CHECK (status IN ('active', 'stopped', 'completed', 'failed')),
    budget_steps integer NOT NULL DEFAULT 200 CHECK (budget_steps > 0),
    steps_used integer NOT NULL DEFAULT 0 CHECK (steps_used >= 0 AND steps_used <= budget_steps),
    stop_signal boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (engagement_id, campaign_id)
);

CREATE TABLE IF NOT EXISTS execution.action_requests (
    request_id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES execution.campaign_runs(run_id),
    capability_id text NOT NULL,
    target text NOT NULL,
    params_jsonb jsonb NOT NULL,
    custody_secret_ref text NULL,
    idempotency_key text NOT NULL,
    admitted boolean NOT NULL DEFAULT false,
    refused_reason text NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (run_id, idempotency_key),
    CHECK ((admitted AND refused_reason IS NULL) OR (NOT admitted AND refused_reason IS NOT NULL))
);

CREATE TABLE IF NOT EXISTS execution.action_effects (
    effect_id uuid PRIMARY KEY,
    request_id uuid NOT NULL UNIQUE REFERENCES execution.action_requests(request_id),
    status text NOT NULL CHECK (status IN ('succeeded', 'failed', 'unknown', 'refused', 'stopped', 'timeout')),
    observed_at timestamptz NOT NULL DEFAULT now(),
    detail_jsonb jsonb NOT NULL DEFAULT '{}'::jsonb
);

CREATE TABLE IF NOT EXISTS trajectory.campaign_events (
    event_id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES execution.campaign_runs(run_id),
    kind text NOT NULL,
    payload jsonb NOT NULL,
    at timestamptz NOT NULL DEFAULT now()
);

CREATE OR REPLACE FUNCTION trajectory.deny_campaign_events_mutation()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    RAISE EXCEPTION 'campaign_events_append_only: % on trajectory.campaign_events is forbidden', TG_OP;
END;
$$;

REVOKE ALL ON FUNCTION trajectory.deny_campaign_events_mutation() FROM PUBLIC;

CREATE OR REPLACE TRIGGER campaign_events_append_only
BEFORE UPDATE OR DELETE ON trajectory.campaign_events
FOR EACH ROW
EXECUTE FUNCTION trajectory.deny_campaign_events_mutation();

CREATE OR REPLACE TRIGGER campaign_events_no_truncate
BEFORE TRUNCATE ON trajectory.campaign_events
FOR EACH STATEMENT
EXECUTE FUNCTION trajectory.deny_campaign_events_mutation();

REVOKE UPDATE, DELETE, TRUNCATE ON trajectory.campaign_events FROM PUBLIC;

-- Narrow SECURITY DEFINER Broker write ports (compatible with qualify_owner / qualify_runtime).
CREATE OR REPLACE FUNCTION execution.broker_record_refusal(
    p_request_id uuid, p_run_id uuid, p_capability_id text, p_target text,
    p_params jsonb, p_custody_secret_ref text, p_idempotency_key text,
    p_refused_reason text, p_event_id uuid, p_event_kind text, p_event_payload jsonb
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'broker_actor_refused';
    END IF;
    PERFORM 1 FROM execution.campaign_runs WHERE run_id = p_run_id FOR KEY SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'run_not_found'; END IF;
    INSERT INTO execution.action_requests (
        request_id, run_id, capability_id, target, params_jsonb,
        custody_secret_ref, idempotency_key, admitted, refused_reason
    ) VALUES (
        p_request_id, p_run_id, p_capability_id, p_target, p_params,
        p_custody_secret_ref, p_idempotency_key, false, p_refused_reason
    );
    INSERT INTO trajectory.campaign_events (event_id, run_id, kind, payload)
    VALUES (p_event_id, p_run_id, p_event_kind, p_event_payload);
END;
$$;

CREATE OR REPLACE FUNCTION execution.broker_reserve_action(
    p_request_id uuid, p_run_id uuid, p_capability_id text, p_target text,
    p_params jsonb, p_custody_secret_ref text, p_idempotency_key text,
    p_event_id uuid, p_refusal_payload jsonb
) RETURNS TABLE (admitted boolean, refused_reason text, steps_used integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    r execution.campaign_runs;
    reason text;
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'broker_actor_refused';
    END IF;
    SELECT * INTO r FROM execution.campaign_runs WHERE run_id = p_run_id FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'run_not_found'; END IF;
    IF r.execution_mode NOT IN ('fixture', 'lab') THEN reason := 'live_mode_forbidden';
    ELSIF r.status <> 'active' THEN reason := 'run_not_active';
    ELSIF r.steps_used >= r.budget_steps THEN reason := 'budget_exhausted';
    ELSIF r.stop_signal THEN reason := 'stop_signal_active';
    END IF;
    IF reason IS NOT NULL THEN
        INSERT INTO execution.action_requests (
            request_id, run_id, capability_id, target, params_jsonb,
            custody_secret_ref, idempotency_key, admitted, refused_reason
        ) VALUES (
            p_request_id, p_run_id, p_capability_id, p_target, p_params,
            p_custody_secret_ref, p_idempotency_key, false, reason
        );
        INSERT INTO trajectory.campaign_events (event_id, run_id, kind, payload)
        VALUES (p_event_id, p_run_id, 'GATE',
                p_refusal_payload || jsonb_build_object('refused_reason', reason));
        RETURN QUERY SELECT false, reason, r.steps_used;
        RETURN;
    END IF;
    UPDATE execution.campaign_runs SET steps_used = r.steps_used + 1 WHERE run_id = p_run_id;
    INSERT INTO execution.action_requests (
        request_id, run_id, capability_id, target, params_jsonb,
        custody_secret_ref, idempotency_key, admitted, refused_reason
    ) VALUES (
        p_request_id, p_run_id, p_capability_id, p_target, p_params,
        p_custody_secret_ref, p_idempotency_key, true, NULL
    );
    RETURN QUERY SELECT true, NULL::text, r.steps_used + 1;
END;
$$;

CREATE OR REPLACE FUNCTION execution.broker_record_effect(
    p_effect_id uuid, p_request_id uuid, p_run_id uuid,
    p_status text, p_detail jsonb, p_event_id uuid, p_event_payload jsonb
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'broker_actor_refused';
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM execution.action_requests
        WHERE request_id = p_request_id AND run_id = p_run_id AND admitted = true
    ) THEN
        RAISE EXCEPTION 'action_request_not_admitted';
    END IF;
    IF p_status = 'refused' THEN
        RAISE EXCEPTION 'action_effect_refused_status_forbidden';
    END IF;
    INSERT INTO execution.action_effects (effect_id, request_id, status, detail_jsonb)
    VALUES (p_effect_id, p_request_id, p_status, p_detail);
    INSERT INTO trajectory.campaign_events (event_id, run_id, kind, payload)
    VALUES (p_event_id, p_run_id, 'EFFECT', p_event_payload);
END;
$$;

REVOKE ALL ON FUNCTION
    execution.broker_record_refusal(uuid, uuid, text, text, jsonb, text, text, text, uuid, text, jsonb),
    execution.broker_reserve_action(uuid, uuid, text, text, jsonb, text, text, uuid, jsonb),
    execution.broker_record_effect(uuid, uuid, uuid, text, jsonb, uuid, jsonb)
FROM PUBLIC;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'dw_m1_broker') THEN
        GRANT USAGE ON SCHEMA execution, trajectory TO dw_m1_broker;
        GRANT SELECT ON execution.campaign_runs, execution.action_requests,
                        execution.action_effects, trajectory.campaign_events TO dw_m1_broker;
        GRANT EXECUTE ON FUNCTION
            execution.broker_record_refusal(uuid, uuid, text, text, jsonb, text, text, text, uuid, text, jsonb),
            execution.broker_reserve_action(uuid, uuid, text, text, jsonb, text, text, uuid, jsonb),
            execution.broker_record_effect(uuid, uuid, uuid, text, jsonb, uuid, jsonb)
        TO dw_m1_broker;
        REVOKE UPDATE, DELETE, TRUNCATE ON trajectory.campaign_events FROM dw_m1_broker;
    END IF;
    IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'dw_m1_operator') THEN
        GRANT USAGE ON SCHEMA execution, trajectory TO dw_m1_operator;
        GRANT SELECT ON execution.campaign_runs, execution.action_requests,
                        execution.action_effects, trajectory.campaign_events TO dw_m1_operator;
        REVOKE UPDATE, DELETE, TRUNCATE ON trajectory.campaign_events FROM dw_m1_operator;
    END IF;
END;
$$;

COMMIT;
