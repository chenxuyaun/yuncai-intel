export interface WeChatDiagnosis {
  code: string | null;
  title: string;
  summary: string;
  detectedIp: string | null;
  steps: string[];
  recommendRichCopy: boolean;
  recommendSettings: boolean;
}

/**
 * Translates raw WeChat Official Account API error messages into calm, actionable
 * plain-Chinese guidance without exposing sensitive credentials.
 */
export function diagnoseWeChatError(rawError: string): WeChatDiagnosis {
  const msg = rawError || '';
  const codeMatch = msg.match(/errcode[:\s"]*(\d+)/i);
  const code = codeMatch ? codeMatch[1] : null;

  // 40164: egress IP not in WeChat IP whitelist
  if (code === '40164' || /invalid ip|not in whitelist/i.test(msg)) {
    const ipv4Match = msg.match(/\b(\d{1,3}(?:\.\d{1,3}){3})\b/);
    const detectedIp = ipv4Match ? ipv4Match[1] : null;
    return {
      code: '40164',
      title: '当前网络出口 IP 不在公众号白名单里',
      summary: detectedIp
        ? `微信拦截了本次推送，因为你当前的上网 IP（${detectedIp}）还没有加进公众号后台的 IP 白名单。`
        : '微信拦截了本次推送，因为你当前的公网出口 IP 还没有加进公众号后台的 IP 白名单。',
      detectedIp,
      steps: [
        '不想折腾白名单？直接点下方「一键复制公众号排版」，去公众号编辑器里 Ctrl+V 粘贴，排版会自动保留。',
        detectedIp
          ? `如果要直推草稿箱：登录微信公众平台 → 设置与开发 → 基本配置 → IP 白名单，添加 ${detectedIp}（保存后 1 分钟内生效）。`
          : '如果要直推草稿箱：登录微信公众平台 → 设置与开发 → 基本配置 → IP 白名单，添加你当前的公网 IP。',
        '如果电脑开了代理或梯子，请把 api.weixin.qq.com 设为直连，避免出口 IP 经常变动。',
      ],
      recommendRichCopy: true,
      recommendSettings: false,
    };
  }

  // 48001: account lacks API authorization (common on personal / unverified accounts)
  if (code === '48001' || /api unauthorized/i.test(msg)) {
    return {
      code: '48001',
      title: '当前公众号没有草稿箱接口权限',
      summary:
        '微信官方限制了个人号或未认证账号调用草稿箱直推接口，这是微信平台的账号权限限制，不是文章本身的问题。',
      detectedIp: null,
      steps: [
        '最省事的办法：直接点下方「一键复制公众号排版」，粘贴到微信公众平台编辑器里即可保留完整排版。',
        '如果文章带了封面或正文配图，可同时把配图下载到本地，直接拖进编辑器对应位置。',
      ],
      recommendRichCopy: true,
      recommendSettings: false,
    };
  }

  // Missing config or invalid AppID / AppSecret (40001 / 40125 / 40013)
  if (
    code === '40001' ||
    code === '40125' ||
    code === '40013' ||
    /WECHAT_APP_ID|WECHAT_APP_SECRET|未配置.*微信/i.test(msg)
  ) {
    return {
      code,
      title: '还没配好公众号凭据（或密钥已失效）',
      summary:
        '直推微信草稿箱需要公众号的 AppID 和 AppSecret；你也可以完全不配置，直接用「复制公众号排版」带走文章。',
      detectedIp: null,
      steps: [
        '免配置直接使用：点下方「一键复制公众号排版」，直接贴进公众号编辑器即可。',
        '如需直推草稿箱：点「打开设置」，核对公众号 AppID 与 AppSecret 是否填写正确、是否已被重置。',
      ],
      recommendRichCopy: true,
      recommendSettings: true,
    };
  }

  // 45002: article content exceeds WeChat size limit
  if (code === '45002' || /content size out of limit/i.test(msg)) {
    return {
      code: '45002',
      title: '文章体积超出了微信草稿箱单篇上限',
      summary: '正文过长或内容体积偏大，微信草稿接口拒收了这篇内容。',
      detectedIp: null,
      steps: [
        '你可以在左边对话里说「帮我精简压缩一下篇幅」，缩短后再试。',
        '或者点「一键复制公众号排版」直接粘贴进编辑器微调。',
      ],
      recommendRichCopy: true,
      recommendSettings: false,
    };
  }

  // 40113 / 40007: media/image format issue
  if (code === '40113' || code === '40007' || /media_id|封面|uploadimg/i.test(msg)) {
    return {
      code,
      title: '封面或配图上传到微信素材库时失败了',
      summary: '微信对图片格式或大小校验未通过，文章正文本身已经完整保存。',
      detectedIp: null,
      steps: [
        '可以先点「一键复制公众号排版」把文章带走，配图单独下载后手动上传。',
        '也可以在左边说「重新生成一张封面图」后再试一次直推。',
      ],
      recommendRichCopy: true,
      recommendSettings: false,
    };
  }

  return {
    code,
    title: '暂时没能推进微信草稿箱',
    summary: '微信接口返回了异常，但你的文章和图片都在这里完好保留着，不用担心丢失。',
    detectedIp: null,
    steps: [
      '推荐先点下方「一键复制公众号排版」，直接粘贴到公众号后台，不影响发文。',
      '如果想查具体原因，可稍后重试或在设置中检查公众号连接状态。',
    ],
    recommendRichCopy: true,
    recommendSettings: false,
  };
}
