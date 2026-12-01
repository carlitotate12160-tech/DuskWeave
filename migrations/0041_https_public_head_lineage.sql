-- DW-M1-PUBLIC-HTTPS-EFFECT-LINEAGE-R1: forward public HEAD application-lineage migration over 0040.
-- Replaces exactly five functions:
--   1. terrain.current_dns_context_view(jsonb)
--   2. execution.private_live_attempt_bound(execution.live_effect_sessions)
--   3. execution.private_live_https_result_shape(jsonb, jsonb, text, bigint)
--   4. execution.live_https_loop_head_reserve(uuid, integer)
--   5. execution.block_https_loop_head(uuid, integer, text)
-- Preserves legacy DNS, LAB, controlled-fixture rules, catalog properties, and ACLs.
BEGIN;

-- 1. terrain.current_dns_context_view(jsonb) from latest 0027 body + 0032 search_path + exact public HTTPS tuple exception.
CREATE OR REPLACE FUNCTION terrain.current_dns_context_view(p_query jsonb)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    q jsonb; k text; elem jsonb;
    v_e uuid; v_c uuid; v_vantage uuid; v_resolver text;
    v_assets uuid[] := ARRAY[]::uuid[];
    v_claim_ids uuid[] := ARRAY[]::uuid[];
    v_has_claim_filter boolean := false;
    m mission.missions%ROWTYPE; reg mission.registration_outbox%ROWTYPE;
    f jsonb; policy jsonb; infer_perm jsonb;
    v_now bigint := floor(extract(epoch FROM transaction_timestamp()))::bigint;
    v_total integer := 0; v_omitted integer := 0;
    v_claims jsonb := '[]'::jsonb;
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER')
       OR EXISTS (SELECT 1 FROM unnest(ARRAY['dw_m1_cognition','dw_m1_trajectory','dw_m1_terrain']) g WHERE pg_has_role(session_user, g, 'MEMBER'))
       OR current_setting('fsync') <> 'on' OR current_setting('full_page_writes') <> 'on' OR current_setting('synchronous_commit') <> 'on'
       OR EXISTS (SELECT 1 FROM pg_roles a WHERE pg_has_role(session_user, a.oid, 'SET') AND (
            a.rolsuper OR a.rolbypassrls OR a.rolcreaterole OR a.rolcreatedb
            OR EXISTS (SELECT 1 FROM pg_namespace n WHERE n.nspname IN ('mission','trajectory','execution','cognition','terrain')
                       AND (has_schema_privilege(a.oid, n.oid, 'CREATE') OR pg_has_role(a.oid, n.nspowner, 'MEMBER')))
            OR EXISTS (SELECT 1 FROM pg_class t JOIN pg_namespace n ON n.oid = t.relnamespace
                       WHERE n.nspname IN ('mission','trajectory','execution','cognition','terrain') AND t.relkind = 'r'
                       AND (pg_has_role(a.oid, t.relowner, 'MEMBER')
                            OR has_table_privilege(a.oid, t.oid, 'UPDATE,DELETE,TRUNCATE,TRIGGER')
                            OR has_any_column_privilege(a.oid, t.oid, 'UPDATE')
                            OR (n.nspname = 'terrain' AND (has_table_privilege(a.oid, t.oid, 'SELECT,INSERT') OR has_any_column_privilege(a.oid, t.oid, 'SELECT,INSERT')))
                            OR (n.nspname IN ('cognition','execution') AND (has_table_privilege(a.oid, t.oid, 'INSERT') OR has_any_column_privilege(a.oid, t.oid, 'INSERT'))))))) THEN
        RAISE EXCEPTION 'unqualified_terrain_reader' USING ERRCODE = '42501';
    END IF;
    IF jsonb_typeof(p_query) IS DISTINCT FROM 'object' OR octet_length(p_query::text) > 4096 THEN
        RAISE EXCEPTION 'terrain_view_query_refused';
    END IF;
    q := '{"claim_ids":null}'::jsonb || p_query;
    IF (q - ARRAY['version','engagement_id','campaign_id','operator_ref','expected_mission_revision','goal_ref','exercise_mode','selected_assets','claim_ids']) <> '{}'::jsonb THEN
        RAISE EXCEPTION 'terrain_view_query_refused';
    END IF;
    FOREACH k IN ARRAY ARRAY['version','engagement_id','campaign_id','operator_ref','goal_ref','exercise_mode'] LOOP
        IF jsonb_typeof(q->k) IS DISTINCT FROM 'string' THEN RAISE EXCEPTION 'terrain_view_query_refused'; END IF;
    END LOOP;
    FOREACH k IN ARRAY ARRAY['engagement_id','campaign_id','operator_ref','goal_ref'] LOOP
        IF (q->>k) !~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
           OR (q->>k)::uuid = '00000000-0000-0000-0000-000000000000'::uuid THEN
            RAISE EXCEPTION 'terrain_view_query_refused';
        END IF;
    END LOOP;
    IF q->>'version' <> 'm1_terrain_context_view_query_v1'
       OR jsonb_typeof(q->'expected_mission_revision') IS DISTINCT FROM 'number'
       OR (q->>'expected_mission_revision') <> '1'
       OR q->>'exercise_mode' NOT IN ('blind','defender_informed')
       OR jsonb_typeof(q->'selected_assets') IS DISTINCT FROM 'array'
       OR jsonb_array_length(q->'selected_assets') NOT BETWEEN 1 AND 8
       OR (SELECT count(DISTINCT value) FROM jsonb_array_elements(q->'selected_assets')) <> jsonb_array_length(q->'selected_assets') THEN
        RAISE EXCEPTION 'terrain_view_query_refused';
    END IF;
    FOR elem IN SELECT value FROM jsonb_array_elements(q->'selected_assets') LOOP
        IF jsonb_typeof(elem) IS DISTINCT FROM 'string'
           OR (elem#>>'{}') !~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
           OR (elem#>>'{}')::uuid = '00000000-0000-0000-0000-000000000000'::uuid THEN
            RAISE EXCEPTION 'terrain_view_query_refused';
        END IF;
        v_assets := array_append(v_assets, (elem#>>'{}')::uuid);
    END LOOP;
    IF q->'claim_ids' <> 'null'::jsonb THEN
        IF jsonb_typeof(q->'claim_ids') IS DISTINCT FROM 'array'
           OR jsonb_array_length(q->'claim_ids') NOT BETWEEN 1 AND 8
           OR (SELECT count(DISTINCT value) FROM jsonb_array_elements(q->'claim_ids')) <> jsonb_array_length(q->'claim_ids') THEN
            RAISE EXCEPTION 'terrain_view_query_refused';
        END IF;
        v_has_claim_filter := true;
        FOR elem IN SELECT value FROM jsonb_array_elements(q->'claim_ids') LOOP
            IF jsonb_typeof(elem) IS DISTINCT FROM 'string'
               OR (elem#>>'{}') !~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
               OR (elem#>>'{}')::uuid = '00000000-0000-0000-0000-000000000000'::uuid THEN
                RAISE EXCEPTION 'terrain_view_query_refused';
            END IF;
            v_claim_ids := array_append(v_claim_ids, (elem#>>'{}')::uuid);
        END LOOP;
    END IF;
    v_e := (q->>'engagement_id')::uuid; v_c := (q->>'campaign_id')::uuid;
    SELECT * INTO m FROM mission.missions WHERE engagement_id = v_e AND campaign_id = v_c;
    IF NOT FOUND THEN RAISE EXCEPTION 'terrain_authority_unavailable'; END IF;
    SELECT * INTO reg FROM mission.registration_outbox WHERE engagement_id = v_e AND campaign_id = v_c AND operation_id = m.operation_id;
    IF NOT FOUND THEN RAISE EXCEPTION 'terrain_authority_unavailable'; END IF;
    f := reg.contract->'fields'; policy := f->'m1_permission'; infer_perm := f->'m1_inference_permission';
    IF ((reg.contract @> jsonb_build_object('engagement_id',m.engagement_id,'campaign_id',m.campaign_id,'operation_id',m.operation_id,
          'event_id',reg.event_id,'producer','mission','kind','mission_registered','owner_revision',m.revision)) IS NOT TRUE
       OR (f @> jsonb_build_object('operator_ref',m.operator_ref,'goal_ref',m.goal_ref,'authority_ref',m.authority_ref,
          'authority_revision',m.authority_revision,'included_assets',m.included_assets,'excluded_assets',m.excluded_assets,
          'exercise_mode',m.exercise_mode,'starts_at',m.starts_at,'ends_at',m.ends_at)) IS NOT TRUE
       OR m.revision <> 1 OR q->>'operator_ref' <> m.operator_ref::text OR q->>'goal_ref' <> m.goal_ref::text
       OR q->>'exercise_mode' <> m.exercise_mode OR policy->>'policy_version' IS DISTINCT FROM '1'
       OR NOT (m.starts_at <= v_now AND v_now < m.ends_at)
       OR NOT ((policy->>'starts_at')::bigint <= v_now AND v_now < (policy->>'ends_at')::bigint)
       OR NOT ((infer_perm->>'starts_at')::bigint <= v_now AND v_now < (infer_perm->>'ends_at')::bigint)
       OR NOT coalesce(infer_perm->'field_classes' ? 'owner_qualified_summaries', false)
       OR NOT EXISTS (SELECT 1 FROM trajectory.registration_history h
                      WHERE h.engagement_id = v_e AND h.campaign_id = v_c
                        AND h.operation_id = m.operation_id AND h.event_id = reg.event_id AND h.status = 'accepted')
       OR EXISTS (SELECT 1 FROM trajectory.registration_history h
                  WHERE h.engagement_id = v_e AND h.campaign_id = v_c AND h.status = 'anomaly')
       OR EXISTS (SELECT 1 FROM mission.withdrawals w WHERE w.engagement_id = v_e AND w.campaign_id = v_c)) IS NOT FALSE THEN
        RAISE EXCEPTION 'terrain_authority_unavailable';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(v_assets) a
               WHERE NOT (m.included_assets @> to_jsonb(a)) OR (m.excluded_assets @> to_jsonb(a))) THEN
        RAISE EXCEPTION 'terrain_authority_unavailable';
    END IF;
    BEGIN
    v_vantage := (policy->>'vantage_ref')::uuid; v_resolver := policy->>'resolver_ipv4';
    IF EXISTS (
        SELECT 1 FROM terrain.current_claims cc
        LEFT JOIN terrain.outbox o ON o.engagement_id = cc.engagement_id AND o.campaign_id = cc.campaign_id AND o.operation_id = cc.operation_id
        LEFT JOIN terrain.observations ob ON ob.engagement_id = cc.engagement_id AND ob.campaign_id = cc.campaign_id AND ob.operation_id = cc.operation_id
        LEFT JOIN terrain.materials mat ON mat.engagement_id = cc.engagement_id AND mat.campaign_id = cc.campaign_id AND mat.operation_id = cc.operation_id
        LEFT JOIN terrain.evaluations ev ON ev.engagement_id = cc.engagement_id AND ev.campaign_id = cc.campaign_id AND ev.operation_id = cc.operation_id
        LEFT JOIN terrain.claim_revisions cr ON cr.engagement_id = cc.engagement_id AND cr.campaign_id = cc.campaign_id AND cr.operation_id = cc.operation_id
        WHERE cc.engagement_id = v_e AND cc.campaign_id = v_c
          AND (
              cc.asset_ref = ANY(v_assets)
              OR cr.asset_ref = ANY(v_assets)
              OR ob.asset_ref = ANY(v_assets)
              OR (cc.payload->>'asset_ref') = ANY(SELECT a::text FROM unnest(v_assets) a)
              OR (cr.payload->>'asset_ref') = ANY(SELECT a::text FROM unnest(v_assets) a)
              OR (ob.payload->>'asset_ref') = ANY(SELECT a::text FROM unnest(v_assets) a)
              OR (o.contract#>>'{claim,asset_ref}') = ANY(SELECT a::text FROM unnest(v_assets) a)
          )
          AND (
              NOT v_has_claim_filter
              OR cc.claim_id = ANY(v_claim_ids)
              OR cr.claim_id = ANY(v_claim_ids)
              OR o.claim_id = ANY(v_claim_ids)
              OR (cc.payload->>'claim_id') = ANY(SELECT cid::text FROM unnest(v_claim_ids) cid)
              OR (o.contract#>>'{claim,claim_id}') = ANY(SELECT cid::text FROM unnest(v_claim_ids) cid)
          )
          AND (
              o.operation_id IS NULL OR ob.operation_id IS NULL OR mat.operation_id IS NULL OR ev.operation_id IS NULL OR cr.operation_id IS NULL
              OR o.event_id IS DISTINCT FROM cc.event_id OR o.event_id IS DISTINCT FROM (o.contract->>'event_id')::uuid
              OR o.observation_id IS DISTINCT FROM cc.observation_id OR o.observation_id IS DISTINCT FROM ob.observation_id
              OR o.material_id IS DISTINCT FROM cc.material_id OR o.material_id IS DISTINCT FROM mat.material_id OR mat.observation_id IS DISTINCT FROM ob.observation_id
              OR o.evaluation_id IS DISTINCT FROM cc.evaluation_id OR o.evaluation_id IS DISTINCT FROM ev.evaluation_id OR ev.claim_id IS DISTINCT FROM cc.claim_id
              OR o.claim_id IS DISTINCT FROM cc.claim_id OR o.claim_revision IS DISTINCT FROM cc.claim_revision
              OR cr.claim_id IS DISTINCT FROM cc.claim_id OR cr.claim_revision IS DISTINCT FROM cc.claim_revision
              OR ob.request_hash IS DISTINCT FROM o.request_hash OR o.request_hash IS DISTINCT FROM (o.contract->>'request_hash')
              OR (o.contract->>'kind') IS DISTINCT FROM 'terrain_changed'
              OR (o.contract->'version') IS DISTINCT FROM '1'::jsonb
              OR (o.contract->>'producer') IS DISTINCT FROM 'terrain'
              OR (o.contract->>'publication_obligation') IS DISTINCT FROM 'trajectory.terrain_history.v1'
              OR (o.contract->>'engagement_id')::uuid IS DISTINCT FROM cc.engagement_id
              OR (o.contract->>'campaign_id')::uuid IS DISTINCT FROM cc.campaign_id
              OR (o.contract->>'operation_id')::uuid IS DISTINCT FROM cc.operation_id
              OR ob.payload IS DISTINCT FROM (o.contract->'observation')
              OR mat.payload IS DISTINCT FROM (o.contract->'material') OR ev.payload IS DISTINCT FROM (o.contract->'evaluation')
              OR cr.payload IS DISTINCT FROM (o.contract->'claim') OR cc.payload IS DISTINCT FROM cr.payload
              OR to_jsonb(cr) IS DISTINCT FROM (to_jsonb(cc) - 'event_id')
              OR cc.payload IS DISTINCT FROM ((to_jsonb(cc) - ARRAY['engagement_id','campaign_id','operation_id','event_id','payload']) || jsonb_build_object('temporal_frontier', cc.payload->'temporal_frontier'))
              OR ob.payload IS DISTINCT FROM ((to_jsonb(ob) - ARRAY['request_hash','payload']) || jsonb_build_object('uncertainty_seconds', ob.payload->'uncertainty_seconds'))
              OR mat.payload IS DISTINCT FROM ((to_jsonb(mat) - ARRAY['engagement_id','campaign_id','operation_id','payload']) || jsonb_build_object('qclass', 'IN', 'limitations', mat.payload->'limitations'))
              OR ev.payload IS DISTINCT FROM (to_jsonb(ev) - ARRAY['engagement_id','campaign_id','operation_id','payload'])
              OR ob.correlation_id IS DISTINCT FROM (o.contract->>'correlation_id')::uuid
              OR ob.vantage_ref IS DISTINCT FROM cc.vantage_ref OR ob.resolver_ipv4 IS DISTINCT FROM cc.resolver_ipv4
              OR ob.subject_name IS DISTINCT FROM cc.subject_name OR ob.asset_ref IS DISTINCT FROM cc.asset_ref
              OR ob.perceived_at IS DISTINCT FROM cc.perceived_at OR ob.recorded_at < ob.perceived_at
              OR jsonb_typeof(ob.payload->'uncertainty_seconds') IS DISTINCT FROM 'number'
              OR (ob.payload->>'uncertainty_seconds')::integer NOT BETWEEN 0 AND 300
              OR mat.answers IS DISTINCT FROM cc.answers
              OR jsonb_typeof(mat.payload->'limitations') IS DISTINCT FROM 'array'
              OR jsonb_array_length(mat.payload->'limitations') > 4
              OR jsonb_typeof(cc.answers) IS DISTINCT FROM 'array'
              OR jsonb_array_length(cc.answers) > 4
              OR ev.observation_id IS DISTINCT FROM cc.observation_id OR ev.material_id IS DISTINCT FROM cc.material_id
              OR ev.valid_until IS DISTINCT FROM cc.valid_until
              OR ev.usable_routing_premise IS DISTINCT FROM (ev.outcome = 'qualified_dns_claim' AND cc.claim_status = 'observed' AND NOT cc.conflicted)
              OR cc.previous_claim_revision IS DISTINCT FROM (cc.claim_revision - 1)
              OR jsonb_typeof(cc.payload->'temporal_frontier') IS DISTINCT FROM 'number'
              OR (cc.payload->>'temporal_frontier')::bigint < cc.perceived_at
              OR (o.contract->>'registration_operation_id')::uuid IS DISTINCT FROM m.operation_id
              OR (o.contract->>'registration_event_id')::uuid IS DISTINCT FROM reg.event_id
              OR (o.contract->>'mission_revision')::integer IS DISTINCT FROM 1
              OR NOT (
                  (
                      ob.source_kind = CASE infer_perm->>'execution_mode'
                          WHEN 'controlled_fixture' THEN 'fixture_dns_acquisition'
                          WHEN 'live' THEN 'issued_dns_acquisition'
                          ELSE 'operator_reviewed_dns'
                      END
                      OR (
                          ob.source_kind = 'operator_reviewed_dns'
                          AND (
                              infer_perm->>'version' = 'm1_https_loop_v1'
                              AND infer_perm->>'run_profile' = 'autonomous-https-genai-live-v1'
                              AND infer_perm->>'execution_mode' = 'live'
                          ) IS TRUE
                      )
                  ) IS TRUE
              )
              OR (ob.source_kind='fixture_dns_acquisition' AND NOT EXISTS(SELECT 1 FROM execution.fixture_dns_results b
                  JOIN execution.autonomous_runs x USING(run_id) WHERE b.result=ob.correlation_id AND b.mode='controlled_fixture'
                  AND b.profile='dns-routing-fixture-v1' AND b.release_sha256=x.release_sha256
                  AND (x.e,x.c)=(v_e,v_c) AND b.request->'asset_ref'=to_jsonb(cc.asset_ref)
                  AND b.request->'perceived_at'=to_jsonb(ob.perceived_at)))
              OR (ob.source_kind='issued_dns_acquisition' AND NOT coalesce((
                  SELECT (w.request->>'asset_ref')::uuid=cc.asset_ref AND (w.request->>'perceived_at')::bigint=ob.perceived_at
                  FROM (SELECT execution.private_live_issued_request(v_e,v_c,ob.correlation_id) AS request) w),false))
              OR cc.claim_kind IS DISTINCT FROM 'dns_hostname_ipv4_resolution'
              OR cc.trust_tier IS DISTINCT FROM 'tier_1' OR cc.corroborated IS DISTINCT FROM false
              OR cc.vantage_ref IS DISTINCT FROM v_vantage OR cc.resolver_ipv4 IS DISTINCT FROM v_resolver
              OR NOT EXISTS (
                  SELECT 1 FROM jsonb_array_elements(policy->'contact_rules') cr_rule
                  WHERE (cr_rule->>'asset_ref')::uuid = cc.asset_ref
                    AND (cr_rule->'rule'->>'exact' = cc.subject_name
                         OR cr_rule->'rule'->>'label_suffix' = cc.subject_name
                         OR right(cc.subject_name, length(cr_rule->'rule'->>'label_suffix') + 1) = '.' || (cr_rule->'rule'->>'label_suffix')))
              OR EXISTS (
                  SELECT 1 FROM jsonb_array_elements(policy->'excluded_names') ex_rule
                  WHERE ex_rule->>'exact' = cc.subject_name
                     OR ex_rule->>'label_suffix' = cc.subject_name
                     OR right(cc.subject_name, length(ex_rule->>'label_suffix') + 1) = '.' || (ex_rule->>'label_suffix'))
          )
    ) OR EXISTS (
        SELECT 1 FROM terrain.claim_revisions cr
        WHERE cr.engagement_id = v_e AND cr.campaign_id = v_c
          AND (cr.asset_ref = ANY(v_assets) OR (cr.payload->>'asset_ref') = ANY(SELECT a::text FROM unnest(v_assets) a))
          AND (NOT v_has_claim_filter OR cr.claim_id = ANY(v_claim_ids) OR (cr.payload->>'claim_id') = ANY(SELECT cid::text FROM unnest(v_claim_ids) cid))
          AND NOT EXISTS (
              SELECT 1 FROM terrain.current_claims cc
              WHERE cc.engagement_id = cr.engagement_id AND cc.campaign_id = cr.campaign_id
                AND cc.subject_name = cr.subject_name AND cc.claim_kind = cr.claim_kind
                AND cc.vantage_ref = cr.vantage_ref AND cc.resolver_ipv4 = cr.resolver_ipv4
                AND cc.claim_revision >= cr.claim_revision
          )
    ) THEN
        RAISE EXCEPTION 'terrain_lineage_unavailable';
    END IF;
    SELECT count(*)::integer INTO v_total
    FROM terrain.current_claims cc
    WHERE cc.engagement_id = v_e AND cc.campaign_id = v_c
      AND cc.asset_ref = ANY(v_assets)
      AND (NOT v_has_claim_filter OR cc.claim_id = ANY(v_claim_ids));
    v_omitted := GREATEST(v_total - 8, 0);
    SELECT coalesce(jsonb_agg(item ORDER BY sort_id), '[]'::jsonb) INTO v_claims
    FROM (
        SELECT cc.claim_id AS sort_id,
               jsonb_build_object(
                   'claim_id', cc.claim_id,
                   'claim_revision', cc.claim_revision,
                   'previous_claim_revision', cc.previous_claim_revision,
                   'operation_id', cc.operation_id,
                   'event_id', cc.event_id,
                   'observation_id', cc.observation_id,
                   'material_id', cc.material_id,
                   'evaluation_id', cc.evaluation_id,
                   'asset_ref', cc.asset_ref,
                   'vantage_ref', cc.vantage_ref,
                   'source_kind', ob.source_kind,
                   'claim_kind', cc.claim_kind,
                   'trust_tier', cc.trust_tier,
                   'claim_status', cc.claim_status,
                   'corroborated', cc.corroborated,
                   'conflicted', cc.conflicted,
                   'integrity_hold', held.frontier IS NOT NULL,
                   'hold_frontier', held.frontier,
                   'temporal_frontier', GREATEST((cc.payload->>'temporal_frontier')::bigint, COALESCE(held.frontier, (cc.payload->>'temporal_frontier')::bigint)),
                   'perceived_at', cc.perceived_at,
                   'uncertainty_seconds', (ob.payload->>'uncertainty_seconds')::integer,
                   'valid_until', cc.valid_until,
                   'lowest_ttl_seconds', ev.lowest_ttl_seconds,
                   'answer_count', jsonb_array_length(cc.answers),
                   'completeness', mat.completeness,
                   'limitations', mat.payload->'limitations',
                   'outcome', ev.outcome
               ) AS item
        FROM terrain.current_claims cc
        JOIN terrain.observations ob ON ob.engagement_id = cc.engagement_id AND ob.campaign_id = cc.campaign_id AND ob.operation_id = cc.operation_id
        JOIN terrain.materials mat ON mat.engagement_id = cc.engagement_id AND mat.campaign_id = cc.campaign_id AND mat.operation_id = cc.operation_id
        JOIN terrain.evaluations ev ON ev.engagement_id = cc.engagement_id AND ev.campaign_id = cc.campaign_id AND ev.operation_id = cc.operation_id
        LEFT JOIN LATERAL (
            SELECT max(h.temporal_frontier) AS frontier
            FROM terrain.claim_integrity_holds h
            WHERE h.engagement_id = cc.engagement_id AND h.campaign_id = cc.campaign_id
              AND h.subject_name = cc.subject_name AND h.claim_kind = cc.claim_kind
              AND h.vantage_ref = cc.vantage_ref AND h.resolver_ipv4 = cc.resolver_ipv4
              AND h.temporal_frontier >= (cc.payload->>'temporal_frontier')::bigint
        ) held ON true
        WHERE cc.engagement_id = v_e AND cc.campaign_id = v_c
          AND cc.asset_ref = ANY(v_assets)
          AND (NOT v_has_claim_filter OR cc.claim_id = ANY(v_claim_ids))
        ORDER BY cc.claim_id ASC
        LIMIT 8
    ) s;
    RETURN jsonb_build_object(
        'version', 'm1_terrain_dns_context_view_v1',
        'engagement_id', v_e,
        'campaign_id', v_c,
        'mission_revision', 1,
        'registration_operation_id', m.operation_id,
        'registration_event_id', reg.event_id,
        'vantage_ref', v_vantage,
        'evaluated_at', v_now,
        'selected_assets', q->'selected_assets',
        'claims', v_claims,
        'omitted_by_claim_limit', v_omitted
    );
    EXCEPTION
        WHEN data_exception THEN RAISE EXCEPTION 'terrain_lineage_unavailable';
    END;
EXCEPTION
    WHEN data_exception THEN RAISE EXCEPTION 'terrain_view_query_refused';
END; $$;

-- 2. execution.private_live_attempt_bound(execution.live_effect_sessions) from 0038 + public HEAD-only branch.
CREATE OR REPLACE FUNCTION execution.private_live_attempt_bound(s execution.live_effect_sessions) RETURNS bigint
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    a execution.autonomous_runs; q execution.live_qualifications; reg jsonb; p jsonb; infer_perm jsonb;
    st execution.https_loop_steps; cc terrain.current_claims; ev terrain.evaluations; ob terrain.observations;
    n bigint; now_s bigint; bound bigint; cap_until bigint;
    bound_claim_id uuid; bound_claim_rev integer; bound_claim_until_s bigint;
    is_public boolean;
BEGIN
    IF NOT execution.private_live_actor('dw_m1_broker') OR s.attempt IS NULL THEN
        RAISE EXCEPTION 'live_effect_refused';
    END IF;
    SELECT * INTO a FROM execution.autonomous_runs WHERE run_id = s.run_id;
    IF NOT FOUND
       OR a.request->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
       OR a.request->>'execution_mode' IS DISTINCT FROM 'live'
       OR a.request->>'run_profile' NOT IN ('autonomous-https-genai-lab-v1', 'autonomous-https-genai-live-v1') THEN
        RAISE EXCEPTION 'live_effect_refused';
    END IF;
    is_public := (a.request->>'run_profile' = 'autonomous-https-genai-live-v1');
    IF is_public AND s.attempt_kind IS DISTINCT FROM 'head' THEN
        RAISE EXCEPTION 'live_effect_refused';
    END IF;
    SELECT * INTO q FROM execution.live_qualifications WHERE qualification_ref = a.qualification_ref;
    reg := execution.run_current(s.run_id); p := reg->'fields'->'m1_permission'; infer_perm := reg->'fields'->'m1_inference_permission';
    SELECT * INTO st FROM execution.https_loop_steps WHERE run_id = s.run_id AND step_index = s.step_index;
    n := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
    now_s := n / 1000;
    IF q.qualification_ref IS NULL OR n < q.valid_from_ms OR n >= q.valid_until_ms
       OR q.release_sha256 IS DISTINCT FROM a.release_sha256
       OR st.acquisition_phase IS NULL THEN
        RAISE EXCEPTION 'live_qualification_unavailable';
    END IF;
    IF NOT is_public THEN
        IF q.run_profile IS DISTINCT FROM 'autonomous-https-genai-lab-v1'
           OR q.purpose IS DISTINCT FROM 'HTTPS_LOOP_LAB'
           OR host(q.resolver_ipv4) IS DISTINCT FROM '192.0.2.53' THEN
            RAISE EXCEPTION 'live_qualification_unavailable';
        END IF;
    ELSE
        IF q.run_profile IS DISTINCT FROM 'autonomous-https-genai-live-v1'
           OR q.purpose IS DISTINCT FROM 'LIVE'
           OR (CASE WHEN a.request#>>'{live_binding,qualification_ref}' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
               THEN q.qualification_ref IS DISTINCT FROM (a.request#>>'{live_binding,qualification_ref}')::uuid ELSE true END)
           OR q.resolver_ipv4 IS NULL OR family(q.resolver_ipv4) IS DISTINCT FROM 4 OR masklen(q.resolver_ipv4) IS DISTINCT FROM 32
           OR q.resolver_ipv4 <<= ANY(ARRAY[
               '0.0.0.0/8'::inet, '10.0.0.0/8'::inet, '100.64.0.0/10'::inet,
               '127.0.0.0/8'::inet, '169.254.0.0/16'::inet, '172.16.0.0/12'::inet,
               '192.0.0.0/24'::inet, '192.0.2.0/24'::inet, '192.31.196.0/24'::inet,
               '192.52.193.0/24'::inet, '192.88.99.0/24'::inet, '192.168.0.0/16'::inet,
               '192.175.48.0/24'::inet, '198.18.0.0/15'::inet, '198.51.100.0/24'::inet,
               '203.0.113.0/24'::inet, '224.0.0.0/3'::inet
           ])
           OR host(q.resolver_ipv4) IS DISTINCT FROM (a.request#>>'{live_binding,resolver_ipv4}')
           OR a.request->>'inference_profile' IS DISTINCT FROM 'deepseek-genai-v4-pro-low-v2'
           OR infer_perm->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
           OR infer_perm->>'run_profile' IS DISTINCT FROM 'autonomous-https-genai-live-v1'
           OR infer_perm->>'execution_mode' IS DISTINCT FROM 'live'
           OR infer_perm->>'profile' IS DISTINCT FROM 'deepseek-genai-v4-pro-low-v2'
           OR infer_perm->>'recipient' IS DISTINCT FROM 'https://api.deepseek.com/responses'
           OR (CASE WHEN infer_perm#>>'{live_binding,qualification_ref}' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
               THEN (infer_perm#>>'{live_binding,qualification_ref}')::uuid IS DISTINCT FROM a.qualification_ref ELSE true END)
           OR infer_perm#>>'{live_binding,release_sha256}' IS DISTINCT FROM a.release_sha256
           OR infer_perm#>>'{live_binding,resolver_ipv4}' IS DISTINCT FROM host(q.resolver_ipv4)
           OR s.request->>'run_profile' IS DISTINCT FROM 'autonomous-https-genai-live-v1' THEN
            RAISE EXCEPTION 'live_qualification_unavailable';
        END IF;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM execution.autonomous_control y WHERE y.run_id = s.run_id AND y.phase = st.acquisition_phase AND y.claimed) THEN
        RAISE EXCEPTION 'live_effect_refused';
    END IF;
    bound := least(
        a.deadline_at_ms,
        q.valid_until_ms,
        (reg->'fields'->>'ends_at')::bigint * 1000,
        (p->>'ends_at')::bigint * 1000,
        (reg#>>'{fields,m1_inference_permission,ends_at}')::bigint * 1000,
        st.episode_deadline_ms
    );
    IF s.attempt_kind = 'dns_refresh' THEN
        SELECT * INTO cc FROM terrain.current_claims
        WHERE engagement_id = a.e AND campaign_id = a.c AND claim_id = st.parent_claim_id;
        IF NOT FOUND THEN RAISE EXCEPTION 'live_premise_ineligible'; END IF;
        SELECT * INTO ev FROM terrain.evaluations
        WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id = cc.operation_id;
        IF NOT FOUND OR cc.claim_status <> 'observed' OR cc.conflicted OR cc.corroborated
           OR cc.claim_revision IS DISTINCT FROM st.parent_claim_revision
           OR cc.asset_ref IS DISTINCT FROM st.resolved_asset_ref
           OR cc.subject_name IS DISTINCT FROM st.resolved_hostname
           OR cc.vantage_ref IS DISTINCT FROM (p->>'vantage_ref')::uuid
           OR cc.resolver_ipv4 IS DISTINCT FROM (p->>'resolver_ipv4')
           OR ev.outcome <> 'qualified_dns_claim' OR coalesce(ev.lowest_ttl_seconds, 0) <= 0
           OR now_s < cc.perceived_at
           OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(cc.answers) ans WHERE ans->>'ipv4' = st.resolved_ipv4)
           OR EXISTS (SELECT 1 FROM terrain.integrity_conflicts ic WHERE ic.engagement_id = a.e AND ic.campaign_id = a.c AND ic.claim_id = cc.claim_id AND ic.blocks_use)
           OR EXISTS (
               SELECT 1 FROM terrain.claim_integrity_holds h
               WHERE h.engagement_id = a.e AND h.campaign_id = a.c
                 AND h.subject_name = cc.subject_name AND h.claim_kind = cc.claim_kind
                 AND h.vantage_ref = cc.vantage_ref AND h.resolver_ipv4 = cc.resolver_ipv4
                 AND h.temporal_frontier >= (cc.payload->>'temporal_frontier')::bigint
           ) THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        cap_until := least(cc.valid_until, cc.perceived_at + least(ev.lowest_ttl_seconds, 60));
        IF now_s < cap_until THEN RAISE EXCEPTION 'live_premise_ineligible'; END IF;
    ELSIF s.attempt_kind = 'head' THEN
        bound_claim_id := (s.request->>'parent_claim_id')::uuid;
        bound_claim_rev := (s.request->>'parent_claim_revision')::integer;
        bound_claim_until_s := (s.request->>'claim_valid_until_s')::bigint;
        IF bound_claim_id IS NULL OR bound_claim_rev IS DISTINCT FROM s.expected_claim_revision THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        IF is_public AND st.refresh_result_id IS NOT NULL THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        IF st.refresh_result_id IS NULL THEN
            IF bound_claim_id IS DISTINCT FROM st.parent_claim_id
               OR bound_claim_rev IS DISTINCT FROM st.parent_claim_revision THEN
                RAISE EXCEPTION 'live_premise_ineligible';
            END IF;
            SELECT * INTO cc FROM terrain.current_claims
            WHERE engagement_id = a.e AND campaign_id = a.c AND claim_id = st.parent_claim_id;
            IF NOT FOUND THEN RAISE EXCEPTION 'live_premise_ineligible'; END IF;
            IF is_public THEN
                SELECT * INTO ob FROM terrain.observations
                WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id = cc.operation_id;
                IF NOT FOUND OR ob.source_kind NOT IN ('operator_reviewed_dns', 'issued_dns_acquisition')
                   OR (ob.source_kind = 'issued_dns_acquisition' AND NOT coalesce((
                       SELECT (w.request->>'asset_ref')::uuid = cc.asset_ref AND (w.request->>'perceived_at')::bigint = ob.perceived_at
                       FROM (SELECT execution.private_live_issued_request(a.e, a.c, ob.correlation_id) AS request) w), false))
                   OR NOT EXISTS (
                       SELECT 1 FROM terrain.outbox obx
                       JOIN trajectory.terrain_history th ON th.event_id = obx.event_id
                       WHERE (obx.engagement_id, obx.campaign_id, obx.operation_id) = (a.e, a.c, cc.operation_id)
                         AND th.status = 'accepted' AND th.contract = obx.contract
                   )
                   OR EXISTS (
                       SELECT 1 FROM trajectory.terrain_history th2
                       WHERE (th2.engagement_id, th2.campaign_id, th2.operation_id) = (a.e, a.c, cc.operation_id)
                         AND th2.status = 'anomaly'
                   ) THEN
                    RAISE EXCEPTION 'live_premise_ineligible';
                END IF;
            END IF;
        ELSE
            SELECT cc1.* INTO cc
            FROM terrain.observations ob1
            JOIN terrain.evaluations ev1
              ON (ev1.engagement_id, ev1.campaign_id, ev1.operation_id, ev1.observation_id)
               = (ob1.engagement_id, ob1.campaign_id, ob1.operation_id, ob1.observation_id)
            JOIN terrain.current_claims cc1
              ON (cc1.engagement_id, cc1.campaign_id, cc1.operation_id, cc1.claim_id)
               = (ev1.engagement_id, ev1.campaign_id, ev1.operation_id, ev1.claim_id)
            WHERE ob1.engagement_id = a.e AND ob1.campaign_id = a.c
              AND ob1.operation_id = st.terrain_operation_id
              AND ob1.correlation_id = st.refresh_result_id
              AND ob1.source_kind = 'issued_dns_acquisition';
            IF NOT FOUND OR cc.claim_revision <= st.parent_claim_revision THEN
                RAISE EXCEPTION 'live_premise_ineligible';
            END IF;
        END IF;
        IF cc.claim_id IS DISTINCT FROM bound_claim_id
           OR cc.claim_revision IS DISTINCT FROM bound_claim_rev THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        IF is_public AND (
            p->>'resolver_ipv4' IS DISTINCT FROM host(q.resolver_ipv4)
            OR st.resolved_ipv4 IS NULL
            OR st.resolved_ipv4 !~ '^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$'
            OR CASE WHEN st.resolved_ipv4 ~ '^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$'
                THEN host(st.resolved_ipv4::inet) IS DISTINCT FROM st.resolved_ipv4
                    OR family(st.resolved_ipv4::inet) IS DISTINCT FROM 4
                    OR st.resolved_ipv4::inet <<= ANY(ARRAY[
                        '0.0.0.0/8'::inet, '10.0.0.0/8'::inet, '100.64.0.0/10'::inet,
                        '127.0.0.0/8'::inet, '169.254.0.0/16'::inet, '172.16.0.0/12'::inet,
                        '192.0.0.0/24'::inet, '192.0.2.0/24'::inet, '192.31.196.0/24'::inet,
                        '192.52.193.0/24'::inet, '192.88.99.0/24'::inet, '192.168.0.0/16'::inet,
                        '192.175.48.0/24'::inet, '198.18.0.0/15'::inet, '198.51.100.0/24'::inet,
                        '203.0.113.0/24'::inet, '224.0.0.0/3'::inet
                    ])
                ELSE true END
        ) THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        SELECT * INTO ev FROM terrain.evaluations
        WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id = cc.operation_id;
        IF NOT FOUND OR cc.claim_status <> 'observed' OR cc.conflicted OR cc.corroborated
           OR cc.asset_ref IS DISTINCT FROM st.resolved_asset_ref
           OR cc.subject_name IS DISTINCT FROM st.resolved_hostname
           OR cc.vantage_ref IS DISTINCT FROM (p->>'vantage_ref')::uuid
           OR cc.resolver_ipv4 IS DISTINCT FROM (p->>'resolver_ipv4')
           OR ev.outcome <> 'qualified_dns_claim' OR coalesce(ev.lowest_ttl_seconds, 0) <= 0
           OR now_s < cc.perceived_at
           OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(cc.answers) ans WHERE ans->>'ipv4' = st.resolved_ipv4)
           OR EXISTS (SELECT 1 FROM terrain.integrity_conflicts ic WHERE ic.engagement_id = a.e AND ic.campaign_id = a.c AND ic.claim_id = cc.claim_id AND ic.blocks_use)
           OR EXISTS (
               SELECT 1 FROM terrain.claim_integrity_holds h
               WHERE h.engagement_id = a.e AND h.campaign_id = a.c
                 AND h.subject_name = cc.subject_name AND h.claim_kind = cc.claim_kind
                 AND h.vantage_ref = cc.vantage_ref AND h.resolver_ipv4 = cc.resolver_ipv4
                 AND h.temporal_frontier >= (cc.payload->>'temporal_frontier')::bigint
           ) THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        cap_until := least(cc.valid_until, cc.perceived_at + least(ev.lowest_ttl_seconds, 60));
        cap_until := least(cap_until, bound_claim_until_s);
        IF n >= cap_until * 1000 THEN
            RAISE EXCEPTION 'live_premise_ineligible';
        END IF;
        bound := least(bound, cap_until * 1000);
    END IF;
    IF bound IS NULL OR bound <= n THEN RAISE EXCEPTION 'live_effect_expired'; END IF;
    RETURN bound;
END $$;

-- 3. execution.private_live_https_result_shape(jsonb, jsonb, text, bigint) from 0038 + profile-bound scope limitation.
CREATE OR REPLACE FUNCTION execution.private_live_https_result_shape(v jsonb, q jsonb, granted text, n_ms bigint) RETURNS boolean
LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    dl bigint; max_dur bigint; earliest bigint; time_cap bigint; handle_end bigint; obs_ms bigint;
    outcome text; code bigint; redir text; tls_cat text; exp_scope text; exp_lim text; sub_lim text;
BEGIN
    IF granted NOT IN ('connect', 'tls', 'head') OR jsonb_typeof(v) IS DISTINCT FROM 'object' OR octet_length(v::text) > 16384
       OR NOT v ?& ARRAY['schema','kind','attempt','session_generation','sequence','outcome','observed_at_ms',
           'network_bytes','header_bytes','status_code','tls_category','redirect','limitations']
       OR v - ARRAY['schema','kind','attempt','session_generation','sequence','outcome','observed_at_ms',
           'network_bytes','header_bytes','status_code','tls_category','redirect','limitations'] <> '{}'
       OR (v->>'schema', v->>'kind', v->>'attempt', v->'session_generation', v->>'sequence')
          IS DISTINCT FROM ('m1_https_ipc_v1', 'RESULT', q->>'attempt', q->'session_generation', '7')
       OR EXISTS (
           SELECT 1 FROM unnest(ARRAY['session_generation','sequence','observed_at_ms','network_bytes','header_bytes','status_code']) k
           WHERE jsonb_typeof(v->k) IS DISTINCT FROM 'number' OR v->>k !~ '^(0|[1-9][0-9]*)$'
       )
       OR jsonb_typeof(v->'outcome') IS DISTINCT FROM 'string' OR jsonb_typeof(v->'tls_category') IS DISTINCT FROM 'string'
       OR jsonb_typeof(v->'redirect') IS DISTINCT FROM 'string' OR jsonb_typeof(v->'limitations') IS DISTINCT FROM 'array' THEN
        RETURN false;
    END IF;
    dl := (q->>'deadline_at_ms')::bigint; max_dur := (q->>'max_duration_ms')::bigint; obs_ms := (v->>'observed_at_ms')::bigint;
    earliest := dl - max_dur; handle_end := dl + 1000; outcome := v->>'outcome';
    time_cap := CASE WHEN outcome = 'timed_out' THEN handle_end ELSE dl END;
    IF obs_ms < earliest OR obs_ms > time_cap OR n_ms > handle_end OR obs_ms > n_ms
       OR (v->>'network_bytes')::bigint > (q#>>'{limits,network_inbound_bytes}')::bigint
       OR (v->>'header_bytes')::bigint > (q#>>'{limits,header_bytes}')::bigint THEN
        RETURN false;
    END IF;
    exp_scope := CASE q->>'run_profile'
        WHEN 'autonomous-https-genai-lab-v1' THEN 'synthetic_https_lab_acquisition_not_public_live'
        WHEN 'autonomous-https-genai-live-v1' THEN 'public_https_single_endpoint_not_whole_host_or_objective'
        ELSE NULL END;
    IF jsonb_array_length(v->'limitations') NOT BETWEEN 2 AND 3
       OR EXISTS (SELECT 1 FROM jsonb_array_elements(v->'limitations') l
           WHERE jsonb_typeof(l) IS DISTINCT FROM 'string' OR length(l#>>'{}') NOT BETWEEN 1 AND 96
              OR position('://' in (l#>>'{}')) > 0 OR position(chr(10) in (l#>>'{}')) > 0)
       OR exp_scope IS NULL OR (v->'limitations'->>0) IS DISTINCT FROM exp_scope THEN
        RETURN false;
    END IF;
    exp_lim := CASE outcome
        WHEN 'head_response' THEN 'head_response_does_not_prove_access_or_objective_completion'
        WHEN 'connection_failed' THEN 'single_endpoint_connection_failed_not_whole_host'
        WHEN 'tls_failed' THEN 'single_endpoint_tls_failed_not_whole_host'
        WHEN 'timed_out' THEN 'single_endpoint_timeout_not_whole_host'
        WHEN 'execution_refused' THEN 'single_endpoint_execution_refused_not_whole_host'
        ELSE NULL END;
    IF exp_lim IS NULL OR (v->'limitations'->>1) IS DISTINCT FROM exp_lim THEN RETURN false; END IF;
    code := (v->>'status_code')::bigint; redir := v->>'redirect'; tls_cat := v->>'tls_category';
    sub_lim := v->'limitations'->>2;
    CASE outcome
        WHEN 'head_response' THEN
            IF granted <> 'head' OR (v->>'header_bytes')::bigint <= 0 OR code NOT BETWEEN 200 AND 599
               OR tls_cat <> 'none' OR jsonb_array_length(v->'limitations') <> 2
               OR redir IS DISTINCT FROM (CASE WHEN code BETWEEN 300 AND 399 THEN 'refused_redirect' ELSE 'none' END) THEN
                RETURN false;
            END IF;
        WHEN 'connection_failed' THEN
            IF granted NOT IN ('connect', 'head') OR (v->>'header_bytes')::bigint <> 0 OR code <> 0
               OR tls_cat <> 'none' OR redir <> 'none' OR jsonb_array_length(v->'limitations') <> 2 THEN
                RETURN false;
            END IF;
        WHEN 'tls_failed' THEN
            IF granted <> 'tls' OR (v->>'header_bytes')::bigint <> 0 OR code <> 0 OR redir <> 'none'
               OR tls_cat NOT IN ('unknown_root', 'hostname_mismatch', 'expired_or_not_yet_valid', 'protocol', 'other_validation')
               OR jsonb_array_length(v->'limitations') <> 3 OR sub_lim IS DISTINCT FROM ('tls_' || tls_cat) THEN
                RETURN false;
            END IF;
        WHEN 'timed_out' THEN
            IF (v->>'header_bytes')::bigint <> 0 OR code <> 0 OR tls_cat <> 'none' OR redir <> 'none'
               OR jsonb_array_length(v->'limitations') <> 2 THEN
                RETURN false;
            END IF;
        WHEN 'execution_refused' THEN
            IF (v->>'header_bytes')::bigint <> 0 OR code <> 0 OR tls_cat <> 'none' OR redir <> 'none' THEN
                RETURN false;
            END IF;
            IF jsonb_array_length(v->'limitations') = 3 THEN
                IF NOT (
                    (granted = 'tls' AND sub_lim IN ('network_byte_limit_exceeded', 'unsupported_http_response'))
                    OR (granted = 'head' AND sub_lim IN ('http_header_limit_exceeded', 'network_byte_limit_exceeded', 'unsupported_http_response', 'malformed_http_response'))
                ) THEN
                    RETURN false;
                END IF;
            END IF;
        ELSE RETURN false;
    END CASE;
    RETURN true;
EXCEPTION WHEN invalid_text_representation OR numeric_value_out_of_range THEN RETURN false;
END $$;

-- 4. execution.live_https_loop_head_reserve(uuid, integer) from 0038 + public HEAD reservation.
CREATE OR REPLACE FUNCTION execution.live_https_loop_head_reserve(r uuid, idx integer) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    a execution.autonomous_runs; st execution.https_loop_steps; prior execution.live_effect_sessions;
    q execution.live_qualifications; reg jsonb; f jsonb; p jsonb; lim jsonb; infer_perm jsonb;
    cc terrain.current_claims; ev terrain.evaluations; ob terrain.observations;
    actor oid; n_ms bigint; now_s bigint; bound bigint; g bigint;
    attempt_id uuid; result_id uuid; request jsonb;
    run_head_used integer; camp_head_used integer; run_ep_used integer; camp_ep_used integer;
    ep_num integer; ep_dl bigint; cap_until bigint; avail bigint; dl_ms bigint;
    is_public boolean;
BEGIN
    SELECT oid INTO actor FROM pg_catalog.pg_roles WHERE rolname = session_user;
    IF NOT execution.private_live_actor('dw_m1_broker') OR idx NOT BETWEEN 1 AND 3 THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_refused';
    END IF;
    SELECT * INTO a FROM execution.autonomous_runs WHERE run_id = r;
    IF NOT FOUND OR a.writer_oid <> actor OR a.request->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
       OR a.request->>'run_profile' NOT IN ('autonomous-https-genai-lab-v1', 'autonomous-https-genai-live-v1')
       OR a.request->>'execution_mode' IS DISTINCT FROM 'live' THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_refused';
    END IF;
    is_public := (a.request->>'run_profile' = 'autonomous-https-genai-live-v1');
    IF a.request->>'inference_profile' IS DISTINCT FROM (CASE WHEN is_public THEN 'deepseek-genai-v4-pro-low-v2' ELSE 'fixture-genai-v4-pro-low-v2' END) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_refused';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(a.e::text || ':' || a.c::text, 0));
    SELECT * INTO prior FROM execution.live_effect_sessions s
    WHERE s.run_id = r AND s.step_index = idx AND s.attempt_kind = 'head' AND s.run_kind = 'm1_https_loop_v1';
    IF FOUND THEN
        IF prior.writer_oid IS DISTINCT FROM actor THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_refused'; END IF;
        RETURN execution.live_attempt_head_record(prior.attempt);
    END IF;
    SELECT * INTO st FROM execution.https_loop_steps s1 WHERE s1.run_id = r AND s1.step_index = idx FOR UPDATE;
    IF NOT FOUND OR st.next_intent_kind IS DISTINCT FROM 'https-head-v1' OR st.head_attempt_id IS NOT NULL
       OR NOT EXISTS (SELECT 1 FROM execution.autonomous_control y WHERE y.run_id = r AND y.phase = st.acquisition_phase AND y.claimed)
       OR st.protection_state IS DISTINCT FROM 'protected' OR st.next_decision_id IS NULL OR st.protected_capacity IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_refused';
    END IF;
    PERFORM 1 FROM execution.session_fences sf WHERE sf.engagement_id = a.e AND sf.campaign_id = a.c FOR UPDATE;
    IF EXISTS (
        SELECT 1 FROM execution.live_effect_sessions ls
        JOIN execution.live_effect_control lc ON lc.attempt = ls.attempt
        WHERE (ls.e, ls.c) = (a.e, a.c)
          AND (lc.phase <> 'closed' OR NOT lc.disposal_confirmed OR (lc.possibly_started AND NOT EXISTS (
              SELECT 1 FROM execution.live_effect_events z WHERE z.attempt = ls.attempt AND z.phase = 'result_recorded'
          )))
    ) OR EXISTS (
        SELECT 1 FROM execution.inference_reservations h WHERE (h.engagement_id, h.campaign_id) = (a.e, a.c)
          AND h.record_revision = 1 AND NOT EXISTS (SELECT 1 FROM execution.inference_closures z WHERE (z.e, z.c, z.d) = (a.e, a.c, h.operation_id))
    ) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_sender_not_closed';
    END IF;
    reg := execution.run_current(r); f := reg->'fields'; p := f->'m1_permission'; lim := p->'campaign_limits'; infer_perm := f->'m1_inference_permission';
    SELECT * INTO q FROM execution.live_qualifications z WHERE z.qualification_ref = a.qualification_ref;
    n_ms := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
    now_s := n_ms / 1000;
    IF q.qualification_ref IS NULL OR n_ms < q.valid_from_ms OR n_ms >= q.valid_until_ms
       OR q.release_sha256 IS DISTINCT FROM a.release_sha256 THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_qualification_unavailable';
    END IF;
    IF NOT is_public THEN
        IF q.run_profile IS DISTINCT FROM 'autonomous-https-genai-lab-v1'
           OR q.purpose IS DISTINCT FROM 'HTTPS_LOOP_LAB'
           OR host(q.resolver_ipv4) IS DISTINCT FROM '192.0.2.53' THEN
            RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_qualification_unavailable';
        END IF;
    ELSE
        IF q.run_profile IS DISTINCT FROM 'autonomous-https-genai-live-v1'
           OR q.purpose IS DISTINCT FROM 'LIVE'
           OR (CASE WHEN a.request#>>'{live_binding,qualification_ref}' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
               THEN q.qualification_ref IS DISTINCT FROM (a.request#>>'{live_binding,qualification_ref}')::uuid ELSE true END)
           OR q.resolver_ipv4 IS NULL OR family(q.resolver_ipv4) IS DISTINCT FROM 4 OR masklen(q.resolver_ipv4) IS DISTINCT FROM 32
           OR q.resolver_ipv4 <<= ANY(ARRAY[
               '0.0.0.0/8'::inet, '10.0.0.0/8'::inet, '100.64.0.0/10'::inet,
               '127.0.0.0/8'::inet, '169.254.0.0/16'::inet, '172.16.0.0/12'::inet,
               '192.0.0.0/24'::inet, '192.0.2.0/24'::inet, '192.31.196.0/24'::inet,
               '192.52.193.0/24'::inet, '192.88.99.0/24'::inet, '192.168.0.0/16'::inet,
               '192.175.48.0/24'::inet, '198.18.0.0/15'::inet, '198.51.100.0/24'::inet,
               '203.0.113.0/24'::inet, '224.0.0.0/3'::inet
           ])
           OR host(q.resolver_ipv4) IS DISTINCT FROM (a.request#>>'{live_binding,resolver_ipv4}')
           OR (CASE WHEN infer_perm#>>'{live_binding,qualification_ref}' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
               THEN (infer_perm#>>'{live_binding,qualification_ref}')::uuid IS DISTINCT FROM a.qualification_ref ELSE true END)
           OR infer_perm#>>'{live_binding,release_sha256}' IS DISTINCT FROM a.release_sha256
           OR infer_perm#>>'{live_binding,resolver_ipv4}' IS DISTINCT FROM host(q.resolver_ipv4) THEN
            RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_qualification_unavailable';
        END IF;
    END IF;
    IF p IS NULL OR jsonb_typeof(p) <> 'object' OR p->>'policy_version' IS DISTINCT FROM '1'
       OR now_s < (f->>'starts_at')::bigint OR now_s >= (f->>'ends_at')::bigint
       OR now_s < (p->>'starts_at')::bigint OR now_s >= (p->>'ends_at')::bigint
       OR NOT (f->'included_assets' @> jsonb_build_array(to_jsonb(st.resolved_asset_ref)))
       OR (f->'excluded_assets' @> jsonb_build_array(to_jsonb(st.resolved_asset_ref)))
       OR st.resolved_path IS DISTINCT FROM (p->>'approved_path') OR st.resolved_path IS DISTINCT FROM '/'
       OR (NOT is_public AND (
           p->>'resolver_ipv4' IS DISTINCT FROM '192.0.2.53'
           OR st.resolved_hostname IS DISTINCT FROM 'head.duskweave.test'
           OR st.resolved_ipv4 IS DISTINCT FROM '198.51.100.10'
       ))
       OR (is_public AND (
           infer_perm IS NULL
           OR infer_perm->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
           OR infer_perm->>'run_profile' IS DISTINCT FROM 'autonomous-https-genai-live-v1'
           OR infer_perm->>'execution_mode' IS DISTINCT FROM 'live'
           OR infer_perm->>'profile' IS DISTINCT FROM 'deepseek-genai-v4-pro-low-v2'
           OR infer_perm->>'recipient' IS DISTINCT FROM 'https://api.deepseek.com/responses'
           OR p->>'resolver_ipv4' IS DISTINCT FROM host(q.resolver_ipv4)
           OR st.resolved_hostname IS NULL OR length(st.resolved_hostname) > 253
           OR st.resolved_hostname !~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$'
           OR st.resolved_ipv4 IS NULL
           OR st.resolved_ipv4 !~ '^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$'
           OR CASE WHEN st.resolved_ipv4 ~ '^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$'
               THEN host(st.resolved_ipv4::inet) IS DISTINCT FROM st.resolved_ipv4
                   OR family(st.resolved_ipv4::inet) IS DISTINCT FROM 4
                   OR st.resolved_ipv4::inet <<= ANY(ARRAY[
                       '0.0.0.0/8'::inet, '10.0.0.0/8'::inet, '100.64.0.0/10'::inet,
                       '127.0.0.0/8'::inet, '169.254.0.0/16'::inet, '172.16.0.0/12'::inet,
                       '192.0.0.0/24'::inet, '192.0.2.0/24'::inet, '192.31.196.0/24'::inet,
                       '192.52.193.0/24'::inet, '192.88.99.0/24'::inet, '192.168.0.0/16'::inet,
                       '192.175.48.0/24'::inet, '198.18.0.0/15'::inet, '198.51.100.0/24'::inet,
                       '203.0.113.0/24'::inet, '224.0.0.0/3'::inet
                   ])
               ELSE true END
       ))
       OR NOT EXISTS (
           SELECT 1 FROM jsonb_array_elements(p->'contact_rules') cr
           WHERE (cr->>'asset_ref')::uuid = st.resolved_asset_ref
             AND (cr->'rule'->>'exact' = st.resolved_hostname OR cr->'rule'->>'label_suffix' = st.resolved_hostname
                  OR right(st.resolved_hostname, length(cr->'rule'->>'label_suffix') + 1) = '.' || (cr->'rule'->>'label_suffix'))
       )
       OR EXISTS (
           SELECT 1 FROM jsonb_array_elements(p->'excluded_names') ex
           WHERE ex->>'exact' = st.resolved_hostname OR ex->>'label_suffix' = st.resolved_hostname
              OR right(st.resolved_hostname, length(ex->>'label_suffix') + 1) = '.' || (ex->>'label_suffix')
       ) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_policy_denied';
    END IF;
    IF EXISTS (
        SELECT 1 FROM execution.https_loop_steps p1
        WHERE p1.run_id = r AND p1.step_index <> idx
          AND (p1.dns_attempt_id IS NOT NULL OR p1.refresh_attempt_id IS NOT NULL OR p1.head_attempt_id IS NOT NULL)
          AND (p1.resolved_asset_ref IS DISTINCT FROM st.resolved_asset_ref OR p1.resolved_hostname IS DISTINCT FROM st.resolved_hostname)
    ) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_scope_refused';
    END IF;
    SELECT count(*) INTO run_head_used FROM execution.live_effect_sessions WHERE run_id = r AND run_kind = 'm1_https_loop_v1' AND attempt_kind = 'head';
    SELECT count(*) INTO camp_head_used FROM (
        SELECT ha.attempt FROM execution.fixture_https_attempts ha JOIN execution.autonomous_runs ar USING (run_id) WHERE (ar.e, ar.c) = (a.e, a.c)
        UNION ALL
        SELECT ls.attempt FROM execution.live_effect_sessions ls WHERE (ls.e, ls.c) = (a.e, a.c) AND ls.attempt_kind = 'head'
    ) ch;
    IF run_head_used >= 2 OR camp_head_used >= least((lim->>'head_requests')::int, (lim->>'tcp_connections')::int) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_head_exhausted';
    END IF;
    SELECT count(*) INTO run_ep_used FROM execution.https_loop_steps WHERE run_id = r AND episode_index IS NOT NULL;
    SELECT count(*) INTO camp_ep_used FROM execution.https_loop_steps WHERE (e, c) = (a.e, a.c) AND episode_index IS NOT NULL;
    camp_ep_used := camp_ep_used
        + (SELECT count(*) FROM execution.fixture_dns_attempts fa JOIN execution.autonomous_runs ar USING (run_id) WHERE (ar.e, ar.c) = (a.e, a.c) AND fa.run_kind = 'legacy')
        + (SELECT count(*) FROM execution.live_effect_sessions ls WHERE (ls.e, ls.c) = (a.e, a.c) AND ls.run_kind = 'legacy');
    IF st.episode_index IS NULL AND (run_ep_used >= 3 OR camp_ep_used >= (lim->>'episodes')::int) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_budget_exhausted';
    END IF;
    bound := least(a.deadline_at_ms, q.valid_until_ms, (f->>'ends_at')::bigint * 1000, (p->>'ends_at')::bigint * 1000, (f#>>'{m1_inference_permission,ends_at}')::bigint * 1000);
    IF bound <= n_ms THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_expired'; END IF;
    IF st.episode_deadline_ms IS NULL THEN
        IF (bound - n_ms) < 314000 THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_time_insufficient'; END IF;
        ep_num := run_ep_used + 1;
        ep_dl := least(n_ms + 60000, bound - 254000);
    ELSE
        ep_num := st.episode_index;
        ep_dl := st.episode_deadline_ms;
        IF n_ms >= ep_dl OR (bound - n_ms) < 254000 OR (bound - ep_dl) < 254000 THEN
            RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_time_insufficient';
        END IF;
    END IF;
    IF is_public AND st.refresh_result_id IS NOT NULL THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible';
    END IF;
    IF st.refresh_result_id IS NULL THEN
        SELECT * INTO cc FROM terrain.current_claims WHERE engagement_id = a.e AND campaign_id = a.c AND claim_id = st.parent_claim_id;
        IF NOT FOUND OR cc.claim_revision IS DISTINCT FROM st.parent_claim_revision THEN
            RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible';
        END IF;
        IF is_public THEN
            SELECT * INTO ob FROM terrain.observations WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id = cc.operation_id;
            IF NOT FOUND OR ob.source_kind NOT IN ('operator_reviewed_dns', 'issued_dns_acquisition')
               OR (ob.source_kind = 'issued_dns_acquisition' AND NOT coalesce((
                   SELECT (w.request->>'asset_ref')::uuid = cc.asset_ref AND (w.request->>'perceived_at')::bigint = ob.perceived_at
                   FROM (SELECT execution.private_live_issued_request(a.e, a.c, ob.correlation_id) AS request) w), false))
               OR NOT EXISTS (
                   SELECT 1 FROM terrain.outbox obx
                   JOIN trajectory.terrain_history th ON th.event_id = obx.event_id
                   WHERE (obx.engagement_id, obx.campaign_id, obx.operation_id) = (a.e, a.c, cc.operation_id)
                     AND th.status = 'accepted' AND th.contract = obx.contract
               )
               OR EXISTS (
                   SELECT 1 FROM trajectory.terrain_history th2
                   WHERE (th2.engagement_id, th2.campaign_id, th2.operation_id) = (a.e, a.c, cc.operation_id)
                     AND th2.status = 'anomaly'
               ) THEN
                RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible';
            END IF;
        END IF;
        SELECT * INTO ev FROM terrain.evaluations WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id = cc.operation_id;
        IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible'; END IF;
    ELSE
        SELECT cc1.* INTO cc
        FROM terrain.observations ob1
        JOIN terrain.evaluations ev1 ON (ev1.engagement_id, ev1.campaign_id, ev1.operation_id, ev1.observation_id) = (ob1.engagement_id, ob1.campaign_id, ob1.operation_id, ob1.observation_id)
        JOIN terrain.current_claims cc1 ON (cc1.engagement_id, cc1.campaign_id, cc1.operation_id, cc1.claim_id) = (ev1.engagement_id, ev1.campaign_id, ev1.operation_id, ev1.claim_id)
        WHERE ob1.engagement_id = a.e AND ob1.campaign_id = a.c AND ob1.operation_id = st.terrain_operation_id
          AND ob1.correlation_id = st.refresh_result_id AND ob1.source_kind = 'issued_dns_acquisition';
        IF NOT FOUND OR cc.claim_revision <= st.parent_claim_revision THEN
            RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible';
        END IF;
        SELECT * INTO ev FROM terrain.evaluations WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id = cc.operation_id;
        IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible'; END IF;
    END IF;
    IF cc.claim_status <> 'observed' OR cc.conflicted OR cc.corroborated
       OR cc.asset_ref IS DISTINCT FROM st.resolved_asset_ref OR cc.subject_name IS DISTINCT FROM st.resolved_hostname
       OR cc.vantage_ref IS DISTINCT FROM (p->>'vantage_ref')::uuid OR cc.resolver_ipv4 IS DISTINCT FROM (p->>'resolver_ipv4')
       OR ev.outcome <> 'qualified_dns_claim' OR coalesce(ev.lowest_ttl_seconds, 0) <= 0 OR now_s < cc.perceived_at
       OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(cc.answers) ans WHERE ans->>'ipv4' = st.resolved_ipv4)
       OR EXISTS (SELECT 1 FROM terrain.integrity_conflicts ic WHERE ic.engagement_id = a.e AND ic.campaign_id = a.c AND ic.claim_id = cc.claim_id AND ic.blocks_use)
       OR EXISTS (
           SELECT 1 FROM terrain.claim_integrity_holds h
           WHERE h.engagement_id = a.e AND h.campaign_id = a.c
             AND h.subject_name = cc.subject_name AND h.claim_kind = cc.claim_kind
             AND h.vantage_ref = cc.vantage_ref AND h.resolver_ipv4 = cc.resolver_ipv4
             AND h.temporal_frontier >= (cc.payload->>'temporal_frontier')::bigint
       ) THEN
        RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible';
    END IF;
    cap_until := least(cc.valid_until, cc.perceived_at + least(ev.lowest_ttl_seconds, 60));
    IF n_ms >= cap_until * 1000 THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_premise_ineligible'; END IF;
    dl_ms := least(n_ms + 5000, ep_dl, bound, cap_until * 1000);
    avail := dl_ms - n_ms;
    IF avail <= 0 THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_time_insufficient'; END IF;
    UPDATE execution.session_fences SET generation = generation + 1, epoch = epoch + 1
    WHERE engagement_id = a.e AND campaign_id = a.c AND operation_id IS NULL AND phase = 'idle'
    RETURNING generation INTO g;
    IF g IS NULL THEN RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'live_effect_session_busy'; END IF;
    attempt_id := gen_random_uuid(); result_id := gen_random_uuid();
    request := jsonb_build_object(
        'schema', 'm1_https_ipc_v1', 'kind', 'REQUEST', 'attempt', attempt_id, 'session_generation', g, 'sequence', 0,
        'engagement_id', a.e, 'campaign_id', a.c, 'decision_id', st.decision_id, 'run_id', r,
        'step_index', idx, 'attempt_kind', 'head', 'result_id', result_id, 'profile', 'https-head-v1',
        'execution_mode', 'live', 'run_profile', a.request->>'run_profile', 'release_sha256', a.release_sha256,
        'qualification_ref', a.qualification_ref, 'asset_ref', st.resolved_asset_ref, 'endpoint_ref', st.resolved_endpoint_ref,
        'hostname', st.resolved_hostname, 'ipv4', st.resolved_ipv4, 'port', 443, 'approved_path', '/', 'method', 'HEAD',
        'parent_claim_id', cc.claim_id, 'parent_claim_revision', cc.claim_revision,
        'resolver_ipv4', p->'resolver_ipv4', 'vantage_ref', p->'vantage_ref',
        'permission_id', f#>'{m1_inference_permission,permission_id}', 'expected_mission_revision', 1,
        'authority_evaluated_at_ms', n_ms, 'claim_valid_until_s', cap_until,
        'episode_deadline_at_ms', ep_dl, 'deadline_at_ms', dl_ms, 'max_duration_ms', avail,
        'limits', jsonb_build_object(
            'network_inbound_bytes', 65536, 'header_bytes', 8192, 'frame_payload_bytes', 16384,
            'control_payload_bytes', 1024, 'max_worker_frames', 16, 'min_tls_version', '1.2',
            'http_version', 'HTTP/1.1', 'max_connects', 1, 'max_requests', 1
        )
    );
    INSERT INTO execution.live_effect_sessions
        (run_id, e, c, generation, writer_oid, mission_revision, decision, attempt, result_ref, request, qualification_ref, deadline_at_ms, run_kind, step_index, attempt_kind, expected_claim_revision)
    VALUES (r, a.e, a.c, g, a.writer_oid, 1, st.decision_id, attempt_id, result_id, request, a.qualification_ref, ep_dl, 'm1_https_loop_v1', idx, 'head', cc.claim_revision);
    INSERT INTO execution.live_effect_control
        (run_id, phase, possibly_started, attempt_deadline_at_ms, disposal_confirmed, attempt, granted_phase)
    VALUES (r, 'reserved', false, dl_ms, false, attempt_id, NULL);
    INSERT INTO execution.live_effect_events
        (run_id, generation, phase, occurred_at_ms, attempt)
    VALUES (r, g, 'reserved', n_ms, attempt_id);
    UPDATE execution.https_loop_steps
    SET episode_index = ep_num, episode_deadline_ms = ep_dl,
        head_attempt_id = attempt_id, head_terrain_operation_id = coalesce(head_terrain_operation_id, gen_random_uuid()),
        status = 'acquisition_running', updated_at_ms = n_ms
    WHERE run_id = r AND step_index = idx;
    RETURN execution.live_attempt_head_record(attempt_id);
END $$;

-- 5. execution.block_https_loop_head(uuid, integer, text) from 0037 + atomic never-started LIVE attempt guard.
CREATE OR REPLACE FUNCTION execution.block_https_loop_head(r uuid, idx integer, reason text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    x execution.autonomous_runs;
    st execution.https_loop_steps;
    ls execution.live_effect_sessions;
    lc execution.live_effect_control;
    actor oid;
    n bigint;
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') OR idx NOT BETWEEN 1 AND 3
       OR reason IS NULL OR length(reason) NOT BETWEEN 1 AND 128 THEN
        RAISE EXCEPTION 'run_terminal_unknown';
    END IF;
    SELECT * INTO x FROM execution.autonomous_runs WHERE run_id = r;
    SELECT oid INTO actor FROM pg_catalog.pg_roles WHERE rolname = session_user;
    IF NOT FOUND OR x.writer_oid <> actor OR x.request->>'version' IS DISTINCT FROM 'm1_https_loop_v1' THEN
        RAISE EXCEPTION 'run_terminal_unknown';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(x.e::text || ':' || x.c::text, 0));
    SELECT * INTO st FROM execution.https_loop_steps s1 WHERE s1.run_id = r AND s1.step_index = idx FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'run_terminal_unknown'; END IF;
    IF st.head_attempt_id IS NOT NULL THEN
        IF x.request->>'execution_mode' IS DISTINCT FROM 'live'
           OR st.status IN ('completed', 'terminal', 'unknown', 'stopped')
           OR st.head_result_id IS NOT NULL OR st.head_outcome IS NOT NULL THEN
            RAISE EXCEPTION 'run_terminal_unknown';
        END IF;
        SELECT * INTO ls FROM execution.live_effect_sessions s2
        WHERE s2.attempt = st.head_attempt_id FOR UPDATE;
        IF NOT FOUND OR ls.run_id IS DISTINCT FROM r OR ls.e IS DISTINCT FROM x.e OR ls.c IS DISTINCT FROM x.c
           OR ls.step_index IS DISTINCT FROM idx OR ls.decision IS DISTINCT FROM st.decision_id
           OR ls.attempt_kind IS DISTINCT FROM 'head'
           OR ls.run_kind IS DISTINCT FROM 'm1_https_loop_v1' OR ls.writer_oid IS DISTINCT FROM actor
           OR ls.request->>'attempt' IS DISTINCT FROM st.head_attempt_id::text
           OR ls.request->>'session_generation' IS DISTINCT FROM ls.generation::text
           OR ls.request->>'run_id' IS DISTINCT FROM r::text
           OR ls.request->>'step_index' IS DISTINCT FROM idx::text THEN
            RAISE EXCEPTION 'run_terminal_unknown';
        END IF;
        SELECT * INTO lc FROM execution.live_effect_control c2
        WHERE c2.attempt = st.head_attempt_id FOR UPDATE;
        IF NOT FOUND OR lc.run_id IS DISTINCT FROM r OR lc.phase IS DISTINCT FROM 'closed'
           OR NOT lc.disposal_confirmed OR lc.possibly_started OR lc.granted_phase IS NOT NULL
           OR EXISTS (
               SELECT 1 FROM execution.live_https_results hr
               WHERE hr.attempt = st.head_attempt_id OR (hr.run_id = r AND hr.step_index = idx)
           )
           OR EXISTS (
               SELECT 1 FROM execution.live_effect_events ev
               WHERE ev.attempt = st.head_attempt_id
                 AND (ev.run_id IS DISTINCT FROM r OR ev.generation IS DISTINCT FROM ls.generation
                      OR ev.phase NOT IN ('reserved', 'stopped', 'closed'))
           )
           OR NOT EXISTS (
               SELECT 1 FROM execution.live_effect_events ev
               WHERE ev.attempt = st.head_attempt_id AND ev.run_id = r
                 AND ev.generation = ls.generation AND ev.phase = 'reserved'
           )
           OR NOT EXISTS (
               SELECT 1 FROM execution.live_effect_events ev
               WHERE ev.attempt = st.head_attempt_id AND ev.run_id = r
                 AND ev.generation = ls.generation AND ev.phase = 'closed'
           ) THEN
            RAISE EXCEPTION 'run_terminal_unknown';
        END IF;
    END IF;
    n := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
    UPDATE execution.https_loop_steps
    SET head_outcome = 'blocked', disposition = reason, updated_at_ms = n
    WHERE run_id = r AND step_index = idx;
END $$;

COMMIT;
