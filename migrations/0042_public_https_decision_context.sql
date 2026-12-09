-- DW-FIX-M1-PUBLIC-HTTPS-DECISION-CONTEXT-R1: truthful public HTTPS decision context over 0041.
-- Adds one read-only Broker accounting port and overrides exactly one function,
-- execution.assert_autonomous_pack, for newly released public HTTPS packs.
-- No table, role membership, reservation or other mutation is introduced.
BEGIN;

-- 1. execution.public_https_effect_snapshot(uuid, uuid, uuid, uuid): a snapshot, never a reservation.
--    Counts follow execution.live_https_loop_head_reserve (0041) exactly: every HEAD session
--    reservation is charged whether or not it started, resolved, failed or closed.
CREATE OR REPLACE FUNCTION execution.public_https_effect_snapshot(e uuid, c uuid, d uuid, r uuid) RETURNS jsonb
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    a execution.autonomous_runs; st execution.https_loop_steps; q execution.live_qualifications;
    reg jsonb; f jsonb; p jsonb; lim jsonb; infer_perm jsonb;
    run_head integer; camp_head integer; run_ep integer; camp_ep integer;
    head_limit integer; ep_limit integer;
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'public_effect_snapshot_refused';
    END IF;
    SELECT * INTO a FROM execution.autonomous_runs x WHERE x.run_id = r;
    IF NOT FOUND OR (a.e, a.c) IS DISTINCT FROM (e, c)
       OR a.writer_oid IS DISTINCT FROM (SELECT g.oid FROM pg_catalog.pg_roles g WHERE g.rolname = session_user)
       OR a.request->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
       OR a.request->>'run_profile' IS DISTINCT FROM 'autonomous-https-genai-live-v1'
       OR a.request->>'execution_mode' IS DISTINCT FROM 'live'
       OR (execution.find_decision_run(e, c, d)).run_id IS DISTINCT FROM r THEN
        RAISE EXCEPTION 'public_effect_snapshot_refused';
    END IF;
    reg := execution.run_current(r);
    SELECT * INTO st FROM execution.https_loop_steps s1 WHERE s1.run_id = r AND s1.decision_id = d;
    SELECT * INTO q FROM execution.live_qualifications z WHERE z.qualification_ref = a.qualification_ref;
    f := reg->'fields'; p := f->'m1_permission'; lim := p->'campaign_limits'; infer_perm := f->'m1_inference_permission';
    IF NOT FOUND OR st.run_id IS NULL OR q.qualification_ref IS NULL
       OR q.run_profile IS DISTINCT FROM 'autonomous-https-genai-live-v1' OR q.purpose IS DISTINCT FROM 'LIVE'
       OR infer_perm->>'run_profile' IS DISTINCT FROM 'autonomous-https-genai-live-v1'
       OR jsonb_typeof(lim) IS DISTINCT FROM 'object' THEN
        RAISE EXCEPTION 'public_effect_snapshot_refused';
    END IF;
    SELECT count(*) INTO run_head FROM execution.live_effect_sessions s2
    WHERE s2.run_id = r AND s2.run_kind = 'm1_https_loop_v1' AND s2.attempt_kind = 'head';
    SELECT count(*) INTO camp_head FROM (
        SELECT ha.attempt FROM execution.fixture_https_attempts ha JOIN execution.autonomous_runs ar USING (run_id) WHERE (ar.e, ar.c) = (a.e, a.c)
        UNION ALL
        SELECT ls.attempt FROM execution.live_effect_sessions ls WHERE (ls.e, ls.c) = (a.e, a.c) AND ls.attempt_kind = 'head'
    ) ch;
    SELECT count(*) INTO run_ep FROM execution.https_loop_steps s3 WHERE s3.run_id = r AND s3.episode_index IS NOT NULL;
    SELECT count(*) INTO camp_ep FROM execution.https_loop_steps s4 WHERE (s4.e, s4.c) = (a.e, a.c) AND s4.episode_index IS NOT NULL;
    camp_ep := camp_ep
        + (SELECT count(*) FROM execution.fixture_dns_attempts fa JOIN execution.autonomous_runs ar USING (run_id) WHERE (ar.e, ar.c) = (a.e, a.c) AND fa.run_kind = 'legacy')
        + (SELECT count(*) FROM execution.live_effect_sessions ls WHERE (ls.e, ls.c) = (a.e, a.c) AND ls.run_kind = 'legacy');
    head_limit := least((lim->>'head_requests')::int, (lim->>'tcp_connections')::int);
    ep_limit := (lim->>'episodes')::int;
    RETURN jsonb_build_object(
        'version', 'm1_public_https_effect_snapshot_v1',
        'evaluated_at', floor(extract(epoch FROM transaction_timestamp()))::bigint,
        'step_index', st.step_index,
        'head', jsonb_build_object('run_limit', 2, 'run_charged', run_head, 'campaign_limit', head_limit,
            'campaign_charged', camp_head, 'remaining', least(greatest(2 - run_head, 0), greatest(head_limit - camp_head, 0))),
        'episodes', jsonb_build_object('run_limit', 3, 'run_charged', run_ep, 'campaign_limit', ep_limit,
            'campaign_charged', camp_ep, 'remaining', least(greatest(3 - run_ep, 0), greatest(ep_limit - camp_ep, 0)),
            'new_episode_required', st.episode_index IS NULL),
        'run_deadline_at_ms', a.deadline_at_ms,
        'authority_until_ms', least(a.deadline_at_ms, q.valid_until_ms, (f->>'ends_at')::bigint * 1000,
            (p->>'ends_at')::bigint * 1000, (infer_perm->>'ends_at')::bigint * 1000)
    );
END $$;

REVOKE ALL ON FUNCTION execution.public_https_effect_snapshot(uuid, uuid, uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION execution.public_https_effect_snapshot(uuid, uuid, uuid, uuid) TO dw_m1_broker;

-- 2. execution.assert_autonomous_pack(uuid, uuid, uuid, jsonb, jsonb) from actual 0040 + corrected public branch.
CREATE OR REPLACE FUNCTION execution.assert_autonomous_pack(e uuid, c uuid, d uuid, p jsonb, cfg jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    x execution.autonomous_runs; expected jsonb; prior jsonb; seed text; permission jsonb;
    registration jsonb; expected_timing text; step_idx integer; has_eps boolean; expected_manifests jsonb;
    eff jsonb; lim jsonb; q execution.live_qualifications; new_ep boolean; fresh_ep boolean; head_avail text;
    head_cap bigint; head_rem bigint; ep_rem bigint; auth_until bigint;
BEGIN
    x := execution.find_decision_run(e, c, d);
    IF x.run_id IS NULL THEN RAISE EXCEPTION 'run_pack_binding_refused'; END IF;
    registration := execution.run_current(x.run_id);
    permission := registration#>'{fields,m1_inference_permission}';
    IF x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4', 'm1_https_loop_v1') THEN
        PERFORM execution.assert_successor_pack(p, registration, x.request);
        IF (p->>'evaluated_at')::bigint > floor(extract(epoch FROM clock_timestamp()))::bigint
           OR (p->>'evaluated_at')::bigint < (registration->>'occurred_at')::bigint THEN
            RAISE EXCEPTION 'run_pack_source_refused';
        END IF;
    END IF;
    expected_timing := CASE WHEN x.request->>'version' IN ('m1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4', 'm1_https_loop_v1')
        AND x.request->>'inference_profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2')
        THEN 'reasoning-bounded-pro-v2' ELSE 'reasoning-bounded-v1' END;
    IF x.request->>'version' = 'm1_https_loop_v1' THEN
        has_eps := EXISTS (
            SELECT 1 FROM jsonb_array_elements(p->'references') ref
            WHERE ref->>'owner' = 'cyber_terrain' AND coalesce(ref->>'id', '') ~ '^endpoint_[0-9]+$'
        );
        IF x.request->>'run_profile' = 'autonomous-https-genai-live-v1' THEN
            -- Corrected public contract: the effect snapshot is required, so stripping it cannot
            -- select the legacy send contract; shape, scope, arithmetic and manifests must agree.
            SELECT st.step_index, st.episode_index IS NULL INTO step_idx, new_ep
            FROM execution.https_loop_steps st WHERE st.run_id = x.run_id AND st.decision_id = d;
            SELECT * INTO q FROM execution.live_qualifications z WHERE z.qualification_ref = x.qualification_ref;
            eff := p#>'{remaining_capacity,effects}';
            lim := registration#>'{fields,m1_permission,campaign_limits}';
            IF step_idx IS NULL OR q.qualification_ref IS NULL OR jsonb_typeof(lim) IS DISTINCT FROM 'object'
               OR p#>'{remaining_capacity,reservation_granted}' IS DISTINCT FROM 'false'::jsonb
               OR NOT (CASE WHEN jsonb_typeof(eff) = 'object' AND jsonb_typeof(eff->'head') = 'object' AND jsonb_typeof(eff->'episodes') = 'object'
                   THEN eff ?& ARRAY['version', 'evaluated_at', 'step_index', 'head', 'episodes', 'run_deadline_at_ms', 'authority_until_ms']
                       AND eff - ARRAY['version', 'evaluated_at', 'step_index', 'head', 'episodes', 'run_deadline_at_ms', 'authority_until_ms'] = '{}'
                       AND (eff->'head') ?& ARRAY['run_limit', 'run_charged', 'campaign_limit', 'campaign_charged', 'remaining']
                       AND (eff->'head') - ARRAY['run_limit', 'run_charged', 'campaign_limit', 'campaign_charged', 'remaining'] = '{}'
                       AND (eff->'episodes') ?& ARRAY['run_limit', 'run_charged', 'campaign_limit', 'campaign_charged', 'remaining', 'new_episode_required']
                       AND (eff->'episodes') - ARRAY['run_limit', 'run_charged', 'campaign_limit', 'campaign_charged', 'remaining', 'new_episode_required'] = '{}'
                       AND jsonb_typeof(eff#>'{episodes,new_episode_required}') = 'boolean'
                       AND (SELECT coalesce(bool_and(jsonb_typeof(n.v) = 'number' AND n.v::text ~ '^(0|[1-9][0-9]{0,15})$'), false) FROM (
                           SELECT value AS v FROM jsonb_each(eff->'head')
                           UNION ALL SELECT value FROM jsonb_each((eff->'episodes') - 'new_episode_required')
                           UNION ALL SELECT eff->'evaluated_at' UNION ALL SELECT eff->'step_index'
                           UNION ALL SELECT eff->'run_deadline_at_ms' UNION ALL SELECT eff->'authority_until_ms') n)
                   ELSE false END) THEN
                RAISE EXCEPTION 'run_pack_binding_refused';
            END IF;
            head_cap := least((lim->>'head_requests')::bigint, (lim->>'tcp_connections')::bigint);
            head_rem := least(greatest(2 - (eff#>>'{head,run_charged}')::bigint, 0), greatest(head_cap - (eff#>>'{head,campaign_charged}')::bigint, 0));
            ep_rem := least(greatest(3 - (eff#>>'{episodes,run_charged}')::bigint, 0),
                greatest((lim->>'episodes')::bigint - (eff#>>'{episodes,campaign_charged}')::bigint, 0));
            auth_until := least(x.deadline_at_ms, q.valid_until_ms, (registration#>>'{fields,ends_at}')::bigint * 1000,
                (registration#>>'{fields,m1_permission,ends_at}')::bigint * 1000,
                (permission->>'ends_at')::bigint * 1000);
            IF eff->>'version' IS DISTINCT FROM 'm1_public_https_effect_snapshot_v1'
               OR eff->'evaluated_at' IS DISTINCT FROM p->'evaluated_at'
               OR (eff->>'step_index')::bigint <> step_idx
               OR (eff#>>'{head,run_limit}')::bigint <> 2 OR (eff#>>'{head,campaign_limit}')::bigint <> head_cap
               OR (eff#>>'{head,remaining}')::bigint <> head_rem
               OR (eff#>>'{episodes,run_limit}')::bigint <> 3 OR (eff#>>'{episodes,campaign_limit}')::bigint <> (lim->>'episodes')::bigint
               OR (eff#>>'{episodes,remaining}')::bigint <> ep_rem
               OR eff#>'{episodes,new_episode_required}' IS DISTINCT FROM to_jsonb(new_ep)
               OR (eff->>'run_deadline_at_ms')::bigint <> x.deadline_at_ms
               OR (eff->>'authority_until_ms')::bigint <> auth_until THEN
                RAISE EXCEPTION 'run_pack_binding_refused';
            END IF;
            fresh_ep := EXISTS (
                SELECT 1 FROM jsonb_array_elements(p->'references') ref
                WHERE ref->>'owner' = 'cyber_terrain' AND coalesce(ref->>'id', '') ~ '^endpoint_[0-9]+$'
                  AND ref->>'freshness' = 'fresh'
                  AND CASE WHEN ref->>'valid_until' ~ '^[1-9][0-9]{0,15}$'
                      THEN (ref->>'valid_until')::bigint > (p->>'evaluated_at')::bigint ELSE false END
            );
            head_avail := CASE
                WHEN step_idx NOT BETWEEN 1 AND 3 OR auth_until <= (p->>'evaluated_at')::bigint * 1000 THEN 'unavailable'
                WHEN NOT has_eps THEN 'requires_dns_premise'
                WHEN head_rem < 1 OR (new_ep AND ep_rem < 1) THEN 'budget_exhausted'
                WHEN NOT fresh_ep THEN 'stale_premise'
                ELSE 'qualified' END;
            expected_manifests := jsonb_build_array(
                jsonb_build_object('availability', 'unavailable', 'execution_mode', 'live', 'profile', 'dns-routing-v2',
                    'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256,
                    'schema', 'm1_dns_ipc_v1', 'transport', 'udp'),
                jsonb_build_object('availability', head_avail, 'execution_mode', 'live', 'profile', 'https-head-v1',
                    'qualification_ref', x.qualification_ref, 'reference', 'https-head-v1', 'release_sha256', x.release_sha256,
                    'schema', 'm1_https_ipc_v1', 'transport', 'tcp_tls_http11_head')
            );
        ELSIF x.request->>'execution_mode' = 'live' THEN
            expected_manifests := jsonb_build_array(
                jsonb_build_object('availability', 'qualified', 'execution_mode', 'live', 'profile', 'dns-routing-v2',
                    'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256,
                    'schema', 'm1_dns_ipc_v1', 'transport', 'udp'),
                jsonb_build_object('availability', CASE WHEN has_eps THEN 'qualified' ELSE 'requires_dns_premise' END,
                    'execution_mode', 'live', 'profile', 'https-head-v1',
                    'qualification_ref', x.qualification_ref, 'reference', 'https-head-v1', 'release_sha256', x.release_sha256,
                    'schema', 'm1_https_ipc_v1', 'transport', 'tcp_tls_http11_head')
            );
        ELSE
            expected_manifests := jsonb_build_array(
                jsonb_build_object('availability', 'qualified', 'execution_mode', 'controlled_fixture', 'profile', 'dns-routing-fixture-v1',
                    'reference', 'dns_udp', 'schema', 'm1_dns_ipc_v1', 'transport', 'udp'),
                jsonb_build_object('availability', CASE WHEN has_eps THEN 'qualified' ELSE 'requires_dns_premise' END,
                    'execution_mode', 'controlled_fixture', 'profile', 'https-head-fixture-v1',
                    'reference', 'https-head-v1', 'schema', 'm1_https_head_request_v1', 'transport', 'tcp_tls_http11_head')
            );
        END IF;
        IF p->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
           OR p->>'inference_profile' IS DISTINCT FROM permission->>'profile'
           OR cfg->>'timing_profile' IS DISTINCT FROM expected_timing
           OR (p->>'run_profile', p->>'execution_mode') IS DISTINCT FROM (x.request->>'run_profile', x.request->>'execution_mode')
           OR (cfg->>'run_profile', cfg->>'execution_mode') IS DISTINCT FROM (p->>'run_profile', p->>'execution_mode')
           OR (cfg->>'profile', cfg->>'recipient') IS DISTINCT FROM (permission->>'profile', permission->>'recipient')
           OR (p->>'engagement_id', p->>'campaign_id', p->>'decision_id') IS DISTINCT FROM (e::text, c::text, d::text)
           OR (x.request->>'execution_mode' = 'live' AND (p->'live_binding' IS DISTINCT FROM permission->'live_binding'
               OR p->>'qualification_purpose' IS DISTINCT FROM CASE x.request->>'run_profile'
                   WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
                   ELSE 'HTTPS_LOOP_LAB' END))
           OR p->'manifests' IS DISTINCT FROM expected_manifests THEN
            RAISE EXCEPTION 'run_pack_binding_refused';
        END IF;
        SELECT st.step_index INTO step_idx FROM execution.https_loop_steps st WHERE st.run_id = x.run_id AND st.decision_id = d;
        IF step_idx IS NULL THEN RAISE EXCEPTION 'run_pack_binding_refused'; END IF;
        IF step_idx = 1 THEN
            IF p->'predecessor' IS DISTINCT FROM '{"availability":"absent","reason":"first_decision"}'::jsonb THEN
                RAISE EXCEPTION 'run_predecessor_refused';
            END IF;
        ELSE
            expected := execution.https_loop_step_predecessor(x.run_id, step_idx);
            prior := p->'predecessor';
            SELECT ref->>'id' INTO seed FROM jsonb_array_elements(p->'references') ref
            WHERE ref->>'owner' = 'operator' AND ref->'entity' = expected->'selected_seed_entity';
            expected := jsonb_set(expected, '{selected_seed_reference}', to_jsonb(seed));
            IF prior->>'hypothesis_summary_omission' = 'byte_bound' AND NOT prior ? 'hypothesis_summary' THEN
                expected := (expected - 'hypothesis_summary') || '{"hypothesis_summary_omission":"byte_bound"}'::jsonb;
            END IF;
            IF seed IS NULL OR prior IS DISTINCT FROM (expected - ARRAY['decision_entity','decision_event','recorded_at','selected_seed_entity'])
               OR NOT EXISTS (
                   SELECT 1 FROM jsonb_array_elements(p->'references') ref
                   WHERE ref->>'id' = 'previous_decision' AND ref->'entity' = expected->'decision_entity'
                     AND ref->'event' = expected->'decision_event' AND ref->>'status' = 'committed_historical_decision'
                     AND ref->>'source' = 'cognition' AND ref->'recorded_at' = expected->'recorded_at'
               ) THEN
                RAISE EXCEPTION 'run_predecessor_refused';
            END IF;
        END IF;
        RETURN;
    END IF;
    IF p->>'version' IS DISTINCT FROM (CASE WHEN x.request->>'version' = 'm1_autonomous_run_request_v4' THEN 'm1_context_pack_autonomous_v4' WHEN x.request->>'version' = 'm1_autonomous_run_request_v3' THEN 'm1_context_pack_autonomous_v3' WHEN x.request->>'version' = 'm1_autonomous_run_request_v2' THEN 'm1_context_pack_autonomous_v2' ELSE 'm1_context_pack_autonomous_v1' END)
       OR (x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4') AND (p->>'inference_profile' IS DISTINCT FROM permission->>'profile' OR cfg->>'timing_profile' IS DISTINCT FROM expected_timing))
       OR (p->>'run_profile', p->>'execution_mode') IS DISTINCT FROM (x.request->>'run_profile', x.request->>'execution_mode')
       OR (cfg->>'run_profile', cfg->>'execution_mode') IS DISTINCT FROM (p->>'run_profile', p->>'execution_mode')
       OR (cfg->>'profile', cfg->>'recipient') IS DISTINCT FROM (permission->>'profile', permission->>'recipient')
       OR (p->>'engagement_id', p->>'campaign_id', p->>'decision_id') IS DISTINCT FROM (e::text, c::text, d::text)
       OR p->'manifests' IS DISTINCT FROM jsonb_build_array(CASE WHEN x.request->>'version' = 'm1_autonomous_run_request_v4'
           THEN jsonb_build_object('availability', 'qualified', 'execution_mode', 'live', 'profile', 'dns-routing-v2', 'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256, 'schema', 'm1_dns_ipc_v1', 'transport', 'udp')
           ELSE jsonb_build_object('availability', 'qualified', 'execution_mode', 'controlled_fixture', 'profile', 'dns-routing-fixture-v1', 'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256, 'schema', 'm1_dns_ipc_v1', 'transport', 'udp') END)
       OR (x.request->>'version' = 'm1_autonomous_run_request_v4' AND (p->'live_binding' IS DISTINCT FROM permission->'live_binding'
           OR p->>'qualification_purpose' IS DISTINCT FROM CASE x.request->>'run_profile' WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE' ELSE 'LAB' END)) THEN
        RAISE EXCEPTION 'run_pack_binding_refused';
    END IF;
    IF d = x.decision_one THEN
        IF p->'predecessor' IS DISTINCT FROM '{"availability":"absent","reason":"first_decision"}'::jsonb THEN
            RAISE EXCEPTION 'run_predecessor_refused';
        END IF;
    ELSE
        expected := execution.run_predecessor(x.run_id);
        prior := p->'predecessor';
        SELECT ref->>'id' INTO seed FROM jsonb_array_elements(p->'references') ref WHERE ref->>'owner' = 'operator' AND ref->'entity' = expected->'selected_seed_entity';
        expected := jsonb_set(expected, '{selected_seed_reference}', to_jsonb(seed));
        IF x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4')
           AND prior->>'hypothesis_summary_omission' = 'byte_bound' AND NOT prior ? 'hypothesis_summary' THEN
            expected := (expected - 'hypothesis_summary') || '{"hypothesis_summary_omission":"byte_bound"}'::jsonb;
        END IF;
        IF seed IS NULL OR prior IS DISTINCT FROM (expected - ARRAY['decision_entity','decision_event','recorded_at','selected_seed_entity'])
           OR NOT EXISTS (
               SELECT 1 FROM jsonb_array_elements(p->'references') ref
               WHERE ref->>'id' = 'previous_decision' AND ref->'entity' = expected->'decision_entity'
                 AND ref->'event' = expected->'decision_event' AND ref->>'status' = 'committed_historical_decision'
                 AND ref->>'source' = 'cognition' AND ref->'recorded_at' = expected->'recorded_at'
           ) THEN
            RAISE EXCEPTION 'run_predecessor_refused';
        END IF;
    END IF;
END $$;

REVOKE ALL ON FUNCTION execution.assert_autonomous_pack(uuid, uuid, uuid, jsonb, jsonb) FROM PUBLIC;

COMMIT;
