import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, tabTo, typeWithKeyboard } from './helpers.js'

test('keeps ontology enabled and explains independent GitHub capability limits after keyboard connection', async ({
  page,
}) => {
  const name = 'degraded-' + randomUUID().slice(0, 8)
  await login(page)
  await enter(page, page.getByRole('button', { name: '+ 프로젝트 연결' }))
  await expect(page.getByRole('checkbox', { name: '온톨로지 사용 (기본 켜짐)' })).toBeChecked()
  await expect(page.getByText('자동화는 수동 검토로 시작합니다.', { exact: false })).toBeVisible()
  await expect(page.getByRole('combobox', { name: '소스코드 공급자' }).getByRole('option')).toHaveText([
    'GitHub',
    'AWS CodeCommit',
  ])
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '프로젝트 이름' }), name)
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '저장소', exact: true }), 'team/' + name)
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '저장소 접근 토큰' }),
    'fixture-source-secret'
  )
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '개발 검사 명령 한 줄에 하나씩' }),
    'node --test'
  )
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '필수 외부 CI 검사 이름 한 줄에 하나씩' }),
    'test'
  )
  await enter(page, page.getByRole('button', { name: '저장소 연결', exact: true }))
  await expect(page.getByRole('combobox', { name: '작업 프로젝트' })).toContainText(name)
  // The worker's other projects are listed too: read the id once the console has selected the new project.
  await expect(page.getByRole('combobox', { name: '작업 프로젝트' }).locator('option:checked')).toHaveText(
    name
  )
  const id = await page.getByRole('combobox', { name: '작업 프로젝트' }).inputValue()
  const panel = page.getByRole('region', { name: '소스 연결 능력' })
  for (const [capability, value] of [
    ['코드 읽기', '확인됨'],
    ['PR 작성', '미확인'],
    ['CI 조회', '사용 불가'],
    ['조건부 병합', '사용 불가'],
  ])
    await expect(
      panel.locator('dl > div').filter({ has: page.getByText(capability!, { exact: true }) })
    ).toContainText(value!)
  await expect(panel.getByText('검사 조회 권한과 대상 브랜치 보호 설정을 확인해 주세요.')).toBeVisible()
  await expect(page.getByRole('heading', { name: '기준선 준비', exact: true })).toBeVisible()
  const final = await state(page, id)
  expect(final.project.ontologyEnabled).toBe(true)
  expect(final.project.connection.capabilities).toMatchObject({
    read: true,
    publish: null,
    checks: false,
    merge: false,
  })
  expect(final.runs).toEqual([])
  expect(final.policies).toEqual([])
  expect(final.pulls).toEqual([])
})

for (const mode of ['profile', 'reconnect'] as const)
  test(`preserves ${mode} edits and the originally reviewed project revision after concurrent changes`, async ({
    page,
    request,
  }) => {
    const project = await prepareProject(request, 'settings-' + randomUUID().slice(0, 8))
    await login(page)
    await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
    if (mode === 'profile') {
      await page.getByText('프로파일 새 개정', { exact: true }).click()
      await typeWithKeyboard(page, page.getByRole('textbox', { name: '프로파일 이름' }), '편집 중 프로파일')
      await typeWithKeyboard(
        page,
        page.getByRole('textbox', { name: '개발 검사 명령', exact: true }),
        'node --test'
      )
      await typeWithKeyboard(
        page,
        page.getByRole('textbox', { name: '필수 외부 CI 검사 이름', exact: true }),
        'test'
      )
    } else {
      await page.getByText('연결 갱신 또는 해제', { exact: true }).click()
      await typeWithKeyboard(page, page.getByRole('textbox', { name: '새 기준 브랜치' }), 'release')
      await typeWithKeyboard(
        page,
        page.getByRole('textbox', { name: '교체할 접근 토큰 (선택)' }),
        'edited-connection-secret'
      )
    }
    const initial = await state(page, project.id)
    const changed = await page.request.patch(`/api/projects/${project.id}`, {
      data: { revision: initial.project.revision, ontologyEnabled: true },
    })
    expect(changed.status()).toBe(200)
    const winner = (await state(page, project.id)).project
    await expect(page.getByText('프로젝트 설정에 새 개정이 있습니다.', { exact: false })).toBeVisible()
    const submitted: number[] = []
    const path = `/api/projects/${project.id}/${mode === 'profile' ? 'profiles' : 'reconnect'}`
    await page.route('**' + path, async (route) => {
      submitted.push(route.request().postDataJSON().revision)
      await route.continue()
    })
    const save = page.getByRole('button', {
      name: mode === 'profile' ? '프로파일 후보 저장' : '능력 확인 후 연결 갱신',
    })
    await enter(page, save)
    await expect(page.getByRole('alert')).toBeVisible()
    expect(submitted).toEqual([initial.project.revision])
    expect((await state(page, project.id)).project).toEqual(winner)
    if (mode === 'profile')
      await expect(page.getByRole('textbox', { name: '프로파일 이름' })).toHaveValue('편집 중 프로파일')
    else {
      await expect(page.getByRole('textbox', { name: '새 기준 브랜치' })).toHaveValue('release')
      await expect(page.getByRole('textbox', { name: '교체할 접근 토큰 (선택)' })).toHaveValue(
        'edited-connection-secret'
      )
    }
    await enter(
      page,
      page.getByRole('button', {
        name: mode === 'profile' ? '현재 프로젝트 개정 확인' : '현재 연결 개정 확인',
      })
    )
    await enter(page, save)
    await expect.poll(() => submitted.length).toBe(2)
    expect(submitted[1]).toBe(winner.revision)
    if (mode === 'profile')
      await expect.poll(async () => (await state(page, project.id)).profiles.length).toBe(2)
    else
      await expect.poll(async () => (await state(page, project.id)).project.connection.branch).toBe('release')
  })

test('connects AWS CodeCommit by keyboard with a delegated role and its required CodeBuild project', async ({
  page,
}) => {
  const name = 'orders-' + randomUUID().slice(0, 8)
  await login(page)
  await enter(page, page.getByRole('button', { name: '+ 프로젝트 연결' }))
  const provider = page.getByRole('combobox', { name: '소스코드 공급자' })
  await tabTo(page, provider)
  await page.keyboard.press('ArrowDown')
  await expect(provider).toHaveValue('codecommit')
  await expect(page.getByRole('textbox', { name: '저장소 접근 토큰' })).toHaveCount(0)
  await expect(page.getByRole('textbox', { name: 'CodeCommit 리전 엔드포인트' })).toHaveValue(
    'https://codecommit.ap-northeast-1.amazonaws.com'
  )
  await expect(page.getByText('장기 접근 키는 받지 않습니다.', { exact: false })).toBeVisible()
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '프로젝트 이름' }), name)
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '저장소 이름' }), name)
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '위임할 IAM 역할 ARN' }),
    'arn:aws:iam::123456789012:role/milo-source'
  )
  await expect(page.getByText('리뷰 등급을 PR 코멘트로 표시합니다.', { exact: false })).toBeVisible()
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '필수 외부 CI (CodeBuild 프로젝트) 한 줄에 하나씩' }),
    'orders-ci'
  )
  await enter(page, page.getByRole('button', { name: '저장소 연결', exact: true }))
  await expect(page.getByRole('combobox', { name: '작업 프로젝트' })).toContainText(name)
  await expect(page.getByText('AWS CodeCommit ·', { exact: false })).toBeVisible()
  const id = await page.getByRole('combobox', { name: '작업 프로젝트' }).inputValue()
  const final = await state(page, id)
  expect(final.project.connection).toMatchObject({ provider: 'codecommit', repository: name.toLowerCase() })
  expect(final.profiles.find((profile) => profile.id === final.project.profileId)?.requiredCi).toEqual([
    'orders-ci',
  ])
  expect(JSON.stringify(final)).not.toContain('arn:aws:iam::123456789012:role/milo-source')
})
